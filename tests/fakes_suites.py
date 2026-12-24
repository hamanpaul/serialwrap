"""Task 5B suite adapter 的替身（5B-1：L1.5 func-test）。

依 plan 10 Task 5B 與 2026-12-01 編排者裁決「T5B（suite adapter）設計對照」第 11、12 項：
- 以 ``fakes_ab_diff`` 的 bridge 產生器為基礎（單向 import），再依 argv／env 改寫成 func-test 真實會寫的
  報告樹：``<report_dir>/<case_id>/bridge/<run_index>/``（run_index 自 0 起，同 func-test），以及每次呼叫的
  root ``func-test-report.json``。
- 程序退出碼與逐案證據分開控制：rc 參數只影響退出碼，不隱含產生逐案 FAIL（plan Task 5B Files 段）。
- spawn 與 terminate 的記錄包在本檔，不改 ``tests/stage3_fakes.py``。
- 不 import ``sw_core``，也不在模組層級 import ``tools.stage3.suites``（被測模組）。

本檔只寫合成資料，不啟動 func-test、daemon、bridge 或 docker。

Task 6（T6-1）另加三項，只存在於假 repo 與替身（2026-12-02 編排者裁決「T6（ab_runner）設計對照」第 2 項）：
- ``GitSnapshot``：以建 env 當下的假 repo 位元組模擬 Git index 與 tool_revision，讓 ``verify_frozen`` 能在假 repo 通過；
- ``AbEnv.frozen_checks()``：只在 context 內 patch T1 的 seed 讀取器與 T3 的執行中工具身分；
- ``ab_env(denominator="fixture-small")``：只改假 repo 內的案例與鎖，把 L1.5 分母縮成最小 invariant 涵蓋子集。
  依 2026-12-01 編排者裁決「5B-1 開工時的兩項」第 4 項，產品碼不得有任何縮小分母的路徑。

建置成本：假 repo 由決定性的合成資料組成，且不含絕對路徑。``l15_manifest`` 以參數組合為鍵，把第一次建好的
假 repo 存成本程序的暫存範本，之後的呼叫直接複製範本再重新 ``load_manifest``，產生的位元組與重新建置相同；
``case_rows`` 依檔案內容的 SHA-256 快取解析結果。兩者都只在替身內，不影響產品碼。
"""

from __future__ import annotations

import atexit
import contextlib
import copy
import hashlib
import json
import os
import pickle
import re
import shutil
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path
from types import MappingProxyType
from typing import Any, Callable, Iterable, Iterator, Mapping, Sequence
from unittest import mock

import yaml

import fakes_ab_diff
import stage3_fakes as fakes
from stage3_fakes import FakeProc, RecordingRunner, sha256_file
from tools.stage3 import ab_manifest, dut_state
from tools.stage3.proc import CmdResult
from tools.stage3.reason_codes import HarnessError


REPO_ROOT = Path(__file__).resolve().parents[1]
CONTEXT_ENV = "SW_STAGE3_RUN_CONTEXT"
BRIDGE_SUITES = ("func-test", "l15-scenario")
PLAIN_CASE = "co-01-line-buffering"
REBOOT_CASE = "l15-reboot-min-guard"
BRIDGE_CASES = (PLAIN_CASE, REBOOT_CASE)
DOCKER_IMAGE = "sw-dut-sim:stage3-test"
DOCKER_IMAGE_ID = "sha256:" + "e" * 64
DOCKER_OVERRIDES: Mapping[str, Any] = MappingProxyType({
    "dut.kind": "docker",
    "dut.image": DOCKER_IMAGE,
    "dut.image_digest": DOCKER_IMAGE_ID,
})
_SCHEMAS = ("ab_manifest.schema.json", "stage3_trusted_pair_map.schema.json")
_PYTHON_DEFAULT_CLI_SHA = hashlib.sha256(b"python-default-cli").hexdigest()
# Task 6 小分母：BRIDGE_CASES 加上涵蓋 L1.5／linux 六個 invariant 的最小 bridge 子集（實測三案）。
INVARIANT_COVER_CASES = (
    "hk-03-deferred-input-flush",
    "l15-multi-source-contention-cli",
    "l15-release-inflight",
)
SMALL_DENOMINATOR_CASES = tuple(sorted({*BRIDGE_CASES, *INVARIANT_COVER_CASES}))
DENOMINATORS = ("full", "fixture-small")
TOOL_REVISION = "1" * 40
_SEED_DIR = "docs/rust-refactor/evidence/denominators"


class _Auto:
    """表示「依 argv／env 自動產生」的哨兵值。"""

    def __repr__(self) -> str:
        return "AUTO"


AUTO: Any = _Auto()


# ---------------------------------------------------------------- 假 repo 與 manifest


_CASE_ROWS_CACHE: dict[str, dict[str, dict[str, Any]]] = {}


def case_rows(repo_root: Path) -> dict[str, dict[str, Any]]:
    """讀取 repo（或假 repo）的 cases.yaml，回傳 case_id → 條目。

    依檔案內容的 SHA-256 快取解析結果；每次回傳深複本，呼叫端改動不影響快取。
    """
    data = (Path(repo_root) / "tests" / "acceptance" / "cases.yaml").read_bytes()
    key = hashlib.sha256(data).hexdigest()
    rows = _CASE_ROWS_CACHE.get(key)
    if rows is None:
        doc = yaml.safe_load(data.decode("utf-8"))
        rows = {row["case_id"]: row for row in doc.get("cases", []) if isinstance(row, dict) and "case_id" in row}
        _CASE_ROWS_CACHE[key] = rows
    return copy.deepcopy(rows)


@contextlib.contextmanager
def yaml_parse_cache() -> Iterator[None]:
    """測試專用：在 context 內以輸入內容為鍵快取 ``yaml.safe_load`` 的結果。

    一次 ``run_ab`` 會在 required_cases、suites 與 ab_manifest 內反覆解析同一份 ``cases.yaml``
    （約數十次）。產品一次只跑一個 run，這個成本可以接受；但 T6 測試檔有數十個 run，純 Python
    解析佔了大半執行時間，會拖長 CI。
    - 只快取 ``str``／``bytes`` 輸入；串流輸入照原樣交給原函式。
    - ``safe_load`` 對這兩種輸入是純函式；每次回傳獨立的新物件，呼叫端改動結果不影響快取或其他呼叫端。
    - 解析失敗不快取，每次照原樣拋出。
    - 快取以「輸入型別＋內容 SHA-256」為鍵，跨測試共用（``safe_load`` 對同一內容恆回相同結構，
      共用不改變任何測試看到的值）；結果以 pickle 位元組保存，每次回傳都是新解出的獨立物件。
      快取有容量上限，超過時丟棄最舊的項目。
    - 離開 context 即還原 ``yaml.safe_load``；context 外的解析不經快取。
    - 產品碼一律以 ``yaml.safe_load(...)`` 呼叫，所以只 patch 這個模組屬性，不改產品碼。
    """
    original = yaml.safe_load

    def cached_safe_load(stream: Any) -> Any:
        if not isinstance(stream, (str, bytes)):
            return original(stream)
        data = stream.encode("utf-8", "surrogatepass") if isinstance(stream, str) else stream
        key = (type(stream).__name__, hashlib.sha256(data).hexdigest(), len(data))
        blob = _YAML_PARSE_CACHE.get(key)
        if blob is None:
            value = original(stream)
            try:
                blob = pickle.dumps(value, protocol=pickle.HIGHEST_PROTOCOL)
            except Exception:  # noqa: BLE001 - 無法序列化的結果不快取，照原樣回深複本
                return copy.deepcopy(value)
            _YAML_PARSE_CACHE[key] = blob
            while len(_YAML_PARSE_CACHE) > _YAML_PARSE_CACHE_LIMIT:
                _YAML_PARSE_CACHE.pop(next(iter(_YAML_PARSE_CACHE)))
        return pickle.loads(blob)

    with mock.patch.object(yaml, "safe_load", cached_safe_load):
        yield


_YAML_PARSE_CACHE: dict[tuple[str, str, int], bytes] = {}
_YAML_PARSE_CACHE_LIMIT = 256


def cases_with_suite(repo_root: Path, suite: str, *, within: Iterable[str] | None = None) -> list[str]:
    rows = case_rows(repo_root)
    pool = rows if within is None else [case for case in within if case in rows]
    return sorted(case for case in pool if rows[case].get("suite") == suite)


def _copy_functest_sources(root: Path) -> None:
    """複製 bridge 案例的 source_ref（func-test cases／scenarios YAML），供 adapter 推導 logical_reboot 次數。"""
    for row in case_rows(REPO_ROOT).values():
        if row.get("suite") not in BRIDGE_SUITES:
            continue
        rel = row.get("source_ref")
        if not isinstance(rel, str) or not rel.endswith(".yaml"):
            continue
        source = REPO_ROOT / rel
        if source.is_file():
            target = root / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(source.read_bytes())


def _install_schemas(root: Path) -> None:
    for name in _SCHEMAS:
        target = root / "tests" / "acceptance" / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes((REPO_ROOT / "tests" / "acceptance" / name).read_bytes())


def _install_comparison_rules(root: Path) -> None:
    """在假 repo 凍結 manifest 前放入 T7B 使用的正規化規則。"""
    target = Path(root) / "contracts" / "ab_normalization.yaml"
    if not target.is_file():
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes((REPO_ROOT / "contracts" / "ab_normalization.yaml").read_bytes())


def _dump_json(path: Path, value: Any) -> None:
    path.write_text(json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
                    encoding="utf-8", newline="\n")


def shrink_l15_denominator(root: Path, keep: Iterable[str] = SMALL_DENOMINATOR_CASES) -> None:
    """只改假 repo：非 keep 的 L1.5 必要案改為 conditional，並同步 seed 附件、source-manifest 與分母鎖。

    兩份 cases.yaml（目前目錄與 seed 附件）以相同規則改寫，兩份 cases.lock.json 的 case_attrs 同步；
    source-manifest 與 ``stage3_required_cases.lock.json`` 的 seed SHA 改為改寫後附件的 SHA，各出口
    ``case_ids`` 依 T1 的 ``_expected_exit_cases`` 重算。L2／L3 列不動。產品碼沒有對應路徑。
    """
    from tools.stage3 import required_cases

    root = Path(root)
    keep_ids = set(keep)
    current: tuple[dict[str, Any], dict[str, Any]] | None = None
    for cases_rel, lock_rel in (
        ("tests/acceptance/cases.yaml", "tests/acceptance/cases.lock.json"),
        (f"{_SEED_DIR}/cases.yaml", f"{_SEED_DIR}/cases.lock.json"),
    ):
        cases_path, lock_path = root / cases_rel, root / lock_rel
        doc = yaml.safe_load(cases_path.read_text(encoding="utf-8"))
        lock = json.loads(lock_path.read_text(encoding="utf-8"))
        for row in doc["cases"]:
            if (row.get("layer") == "L1.5" and row.get("necessity") == "required"
                    and row["case_id"] not in keep_ids):
                row["necessity"] = "conditional"
                lock["case_attrs"][row["case_id"]] = {key: row.get(key) for key in required_cases.CASE_ATTR_KEYS}
        cases_path.write_text(yaml.safe_dump(doc, allow_unicode=True, sort_keys=False),
                              encoding="utf-8", newline="\n")
        _dump_json(lock_path, lock)
        if current is None:
            current = (doc, lock)
    assert current is not None
    manifest_path = root / _SEED_DIR / "source-manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    for source in manifest["sources"]:
        source["sha256"] = sha256_file(root / "docs" / "rust-refactor" / "evidence" / source["attachment"])
    _dump_json(manifest_path, manifest)
    by_path = {source["path"]: source["sha256"] for source in manifest["sources"]}
    required_lock_path = root / "tests" / "acceptance" / "stage3_required_cases.lock.json"
    required_lock = json.loads(required_lock_path.read_text(encoding="utf-8"))
    required_lock["seed"]["cases"]["sha256"] = by_path["tests/acceptance/cases.yaml"]
    required_lock["seed"]["case_lock"]["sha256"] = by_path["tests/acceptance/cases.lock.json"]
    catalog = json.loads((root / "tests" / "acceptance" / "stage_exits.json").read_text(encoding="utf-8"))
    required_lock["exits"] = required_cases._expected_exit_cases(catalog, *current)
    _dump_json(required_lock_path, required_lock)


def _fixture_seed_reader(root: Path, revision: str, repo_path: str) -> bytes | None:
    """fixture-small 的 seed 來源：讀假 repo 內已改寫的附件（只供 T1 在假 repo 重驗）。"""
    from tools.stage3 import required_cases

    if revision != required_cases.SEED_REVISION:
        return None
    attachment = required_cases.SEED_FILES.get(repo_path)
    if attachment is None:
        return None
    path = Path(root) / "docs" / "rust-refactor" / "evidence" / attachment
    return path.read_bytes() if path.is_file() else None


@contextlib.contextmanager
def _small_denominator_repo() -> Iterator[None]:
    """建 manifest 期間，每次寫假 repo 後立即縮小分母，讓 manifest 的凍結 SHA 都取自改寫後的檔案。"""
    original = fakes.write_fake_repo

    def write(root: Path, **kwargs: Any) -> Path:
        out = original(root, **kwargs)
        shrink_l15_denominator(out)
        return out

    with mock.patch.object(fakes, "write_fake_repo", write):
        yield


_TEMPLATES: dict[str, tuple[Path, Path]] = {}
_TEMPLATE_BASE: list[Path] = []


def _template_base() -> Path:
    if not _TEMPLATE_BASE:
        base = Path(tempfile.mkdtemp(prefix="sw-fakes-l15-"))
        atexit.register(shutil.rmtree, base, True)
        _TEMPLATE_BASE.append(base)
    return _TEMPLATE_BASE[0]


def _template_key(**parts: Any) -> str | None:
    """參數組合的穩定鍵；含無法 JSON 序列化的覆寫時回 None（不快取，照常建置）。"""
    try:
        return json.dumps(parts, sort_keys=True, ensure_ascii=False)
    except (TypeError, ValueError):
        return None


def l15_manifest(
    repo: Path,
    *,
    case_ids: Sequence[str] | None = BRIDGE_CASES,
    docker: bool = False,
    acceptance_state: str = "current",
    denominator: str = "full",
    **overrides: Any,
) -> tuple[Path, Any]:
    """建立含 func-test 來源 YAML 的假 repo 與 L1.5 Stage 3 manifest，回傳 (路徑, AbManifest)。

    ``case_ids=None`` 保留 T1 分母鎖的完整出口集合（含 contract-blackbox，5B-1 會 fail closed）。
    ``denominator="fixture-small"`` 時，該集合是 ``SMALL_DENOMINATOR_CASES``（見 ``shrink_l15_denominator``）。
    """
    if denominator not in DENOMINATORS:
        raise ValueError(f"不支援的 denominator：{denominator!r}")
    repo = Path(repo)
    key = _template_key(case_ids=None if case_ids is None else list(case_ids), docker=docker,
                        acceptance_state=acceptance_state, denominator=denominator, overrides=overrides)
    fresh = not repo.exists()
    if key is not None and fresh and key in _TEMPLATES:
        template, rel = _TEMPLATES[key]
        shutil.copytree(template, repo, symlinks=True)
        path = repo / rel
        return path, ab_manifest.load_manifest(path, repo_root=repo)
    shrink = _small_denominator_repo() if denominator == "fixture-small" else contextlib.nullcontext()
    with shrink:
        fakes.write_fake_repo(repo, layer="l1.5", acceptance_state=acceptance_state)
        _install_comparison_rules(repo)
        _copy_functest_sources(repo)
        _install_schemas(repo)
        values: dict[str, Any] = {}
        if case_ids is not None:
            values["case_ids"] = list(case_ids)
        if docker:
            values.update(DOCKER_OVERRIDES)
        values.update(overrides)
        path = fakes.write_ab_manifest(repo, layer="l1.5", acceptance_state=acceptance_state, **values)
    if key is not None and fresh:
        template = _template_base() / f"t{len(_TEMPLATES)}" / "repo"
        shutil.copytree(repo, template, symlinks=True)
        _TEMPLATES[key] = (template, path.relative_to(repo))
    return path, ab_manifest.load_manifest(path, repo_root=repo)


def layer_manifest(repo: Path, *, layer: str) -> tuple[Path, Any]:
    """建立 l2／l3 的假 repo 與 manifest（T6-1 只用來驗證在任何命令前 fail closed；完整替身屬 5B-3）。"""
    repo = Path(repo)
    path = fakes.write_ab_manifest(repo, layer=layer)
    _install_schemas(repo)
    return path, ab_manifest.load_manifest(path, repo_root=repo)


# ---------------------------------------------------------------- Git 快照（Task 6 verify_frozen 用）


def _git_blob_oid(data: bytes) -> str:
    return hashlib.sha1(b"blob " + str(len(data)).encode("ascii") + b"\0" + data).hexdigest()


def _git_tree_oid(members: Sequence[str]) -> str:
    payload = "\0".join(sorted(members)).encode("utf-8")
    return hashlib.sha1(b"tree-members\0" + payload).hexdigest()


def repo_snapshot(root: Path) -> dict[str, bytes]:
    """把假 repo 目前的全部檔案當成 tool_revision 與 index 的內容（補上 T1 鎖 schema）。"""
    root = Path(root)
    schema = root / "tests" / "acceptance" / "stage3_required_cases.schema.json"
    if not schema.exists():
        schema.parent.mkdir(parents=True, exist_ok=True)
        schema.write_bytes((REPO_ROOT / "tests" / "acceptance" / schema.name).read_bytes())
    return {
        path.relative_to(root).as_posix(): path.read_bytes()
        for path in root.rglob("*")
        if path.is_file() and ".git" not in path.parts
    }


class GitSnapshot:
    """以記憶體 blob 快照回答 ``verify_frozen`` 會用到的 git 子命令（同 T3 測試的模擬規則）。"""

    def __init__(self, root: Path, blobs: Mapping[str, bytes], *, contract_revision: str,
                 tool_revision: str = TOOL_REVISION) -> None:
        self.root = Path(root).resolve()
        self.blobs = dict(blobs)
        self.contract_revision = contract_revision
        self.tool_revision = tool_revision
        self.object_types: dict[str, str] = {}

    def answer(self, argv: Sequence[str], *, bytes_output: bool = False) -> CmdResult:
        args = list(argv)
        stdout, rc = self._dispatch(args)
        stderr: Any = "unsupported or unresolved test Git command" if rc == 128 else ""
        if bytes_output:
            stdout = stdout.encode("utf-8")
            stderr = stderr.encode("utf-8")
        return CmdResult(rc=rc, stdout=stdout, stderr=stderr, elapsed_s=0.0, timed_out=False)

    def _dispatch(self, args: list[str]) -> tuple[str, int]:
        last = args[-1] if args else ""
        if "rev-parse" in args and last == "HEAD:contracts":
            return self.contract_revision + "\n", 0
        if "rev-parse" in args and last == "HEAD":
            return self.tool_revision + "\n", 0
        if "rev-parse" in args and last.endswith("^{commit}"):
            revision = last[:-len("^{commit}")]
            return (revision + "\n", 0) if revision == self.tool_revision else ("", 1)
        if "cat-file" in args and "-t" in args:
            object_type = self.object_types.get(last)
            return (object_type + "\n", 0) if object_type else ("", 128)
        if "rev-parse" in args and ":" in last:
            revision, relative = last.split(":", 1)
            if revision != self.tool_revision:
                return "", 1
            if relative in self.blobs:
                oid = _git_blob_oid(self.blobs[relative])
                self.object_types[oid] = "blob"
                return oid + "\n", 0
            members = [path for path in self.blobs if path.startswith(relative.rstrip("/") + "/")]
            if not members:
                return "", 1
            oid = _git_tree_oid(members)
            self.object_types[oid] = "tree"
            return oid + "\n", 0
        if "ls-tree" in args:
            revision = args[args.index("-z") + 1]
            if revision != self.tool_revision:
                return "", 1
            if "--" not in args:
                members = sorted(self.blobs)
            else:
                tree = last.removeprefix(":(literal)").rstrip("/")
                members = sorted(
                    relative for relative in self.blobs
                    if relative.startswith(tree + "/")
                    and "__pycache__" not in relative.split("/")
                    and not relative.endswith(".pyc")
                )
            return "\0".join(members) + ("\0" if members else ""), 0
        if "ls-files" in args:
            if "--" not in args:
                matches = sorted(self.blobs)
            elif last.startswith(":(icase,literal)"):
                requested = last.removeprefix(":(icase,literal)")

                def fold(value: str) -> str:
                    return "".join(chr(ord(char) + 32) if "A" <= char <= "Z" else char for char in value)

                matches = sorted(relative for relative in self.blobs if fold(relative) == fold(requested))
            else:
                relative = last.removeprefix(":(literal)")
                matches = [relative] if relative in self.blobs else []
            return "\0".join(matches) + ("\0" if matches else ""), 0
        if "hash-object" in args:
            candidate = Path(last)
            if not candidate.is_absolute():
                candidate = self.root / candidate
            try:
                return _git_blob_oid(candidate.read_bytes()) + "\n", 0
            except OSError:
                return "", 1
        return "", 128


def make_instance(m: Any, side: Any, *, round: int = 1, base_dir: Path) -> dut_state.Instance:
    """建立記憶體內的實例（不建 /tmp RUN_DIR）；env 與 T5 的側別、artifact 鍵一致。"""
    root = Path(base_dir) / f"r{round}-{side.label}"
    report_dir = root / "report"
    report_dir.mkdir(parents=True, exist_ok=False)
    env = dut_state.side_env({}, side=side.label, round=round)
    env.update(dut_state.artifact_env(m, side))
    return dut_state.Instance(
        side=side.label,
        round=round,
        root=root,
        env=MappingProxyType(dict(env)),
        report_dir=report_dir,
    )


def expected_trees(side: Any) -> dict[str, str]:
    """Task 6 第 2 步凍結的該側 tree（R5-F4）。"""
    return {
        "bundle_tree_sha256": ab_manifest.bundle_tree_sha256(side.bundle_dir),
        "runtime_tree_sha256": ab_manifest.runtime_tree_sha256(side.bundle_dir),
    }


def sideloaded_install(side: Any, target: Path, *, extra: str = "bin/version.dll") -> Path:
    """把該側 bundle 複製到另一個安裝目錄，並加寫一個旁載檔（manifest 與 CLI 位元組不變）。"""
    import shutil

    target = Path(target)
    shutil.copytree(side.bundle_dir, target)
    sideload = target / extra
    sideload.parent.mkdir(parents=True, exist_ok=True)
    sideload.write_bytes(b"sideloaded\n")
    return target


# ---------------------------------------------------------------- func-test 替身


@dataclass
class CaseBehavior:
    """單一 (side, round, case) 的 func-test 替身行為；AUTO 表示依 argv／env 產生真實形狀。"""

    verdict: str = "PASS"                       # PASS／FAIL／INSUFFICIENT_EVIDENCE／SKIP
    rc: int | None = None                       # None：取 FunctestFake 的側別 rc（預設 0）
    timed_out: bool = False                     # True：CmdResult rc=-1、timed_out=True，不寫任何檔
    elapsed_s: float = 0.0
    write_report: bool = True                   # 是否寫 root func-test-report.json
    complete: bool = True                       # root 報告的 complete
    report_case_ids: tuple[str, ...] | None = None   # 覆寫 root 報告 results 的 case_id
    runs: int = 1
    verdicts: tuple[str, ...] | None = None          # repeat 各 iteration 的 verdict；未提供時沿用 verdict
    timed_out_after_runs: int | None = None           # 寫出指定數目的 iteration 後逾時
    reported_evidence_dir: str | None = None          # 覆寫 root result 的 evidence_dir
    closed_cleanly: bool = True
    bridge_failure: str | None = None
    generations: tuple[int, ...] = (1,)         # wire.ndjson 逐筆 dut_generation
    invariants: tuple[tuple[str, str], ...] = () # comparison.json 的真實 invariant 來源列
    image_id: Any = AUTO                        # docker：預設等於 --dut-image
    stage3_context: Any = AUTO                  # AUTO：讀 SW_STAGE3_RUN_CONTEXT；None：不寫；dict：原樣寫
    release_manifest_sha256: Any = AUTO
    identity: str | None = None                 # None：用 FunctestFake 預設；"per_env"／"python_default"
    artifact_overrides: Mapping[str, Any] | None = None
    deployed: Any = AUTO                        # AUTO：量測 env CLI；Path：量測該安裝；None：刪鍵；Mapping：原樣
    deployed_patch: Callable[[dict[str, Any]], Any] | None = None
    daemon_live: Any = AUTO                     # AUTO：本側 bundle 的一筆正確量測；list：原樣寫入（可為 []，不自動補列）
    sockets: tuple[str, ...] | None = None      # cli.ndjson 的 --socket 值；None：每案暫存 socket
    leave_container: bool = False               # docker：留下 sw-dut-<run_id>-g1
    fail_reason: str = "fixture product failure: prompt not observed"
    missing: tuple[str, ...] = ()               # run 目錄內要刪除的相對路徑


@dataclass
class _Outcome:
    rc: int
    timed_out: bool
    elapsed_s: float


class FunctestFake:
    """``RecordingRunner.on("functest:", …)`` 的效果函式：依 argv／env 寫 func-test 報告樹。"""

    def __init__(
        self,
        repo_root: Path,
        *,
        identity: str = "per_env",
        rc: Mapping[str, int | Mapping[int, int]] | None = None,
        product_fail: Mapping[tuple[str, int], str] | None = None,
        pids: Mapping[str, int] | None = None,
        run_index_base: int = 0,
    ) -> None:
        if identity not in {"per_env", "python_default"}:
            raise ValueError(f"不支援的 functest_identity：{identity!r}")
        self.repo_root = Path(repo_root)
        self.rows = case_rows(self.repo_root)
        self.identity = identity
        self.rc = dict(rc or {})
        self.product_fail = dict(product_fail or {})
        self.pids = dict(pids or {"A": 4101, "B": 4202})
        # 真實 func-test 的 run 目錄自 0 起算（runner.py：run_index=iteration）；T7B 現行只收 >0，見 red-5b1.md。
        self.run_index_base = int(run_index_base)
        self.behaviors: dict[tuple[str | None, int | None, str], CaseBehavior] = {}
        self.sources: dict[tuple[str, int], list[dict[str, str]]] = {}
        self.containers: list[str] = []
        self.invocations: list[dict[str, Any]] = []
        self.phase_calls: list[dict[str, Any]] = []
        self.before_command_effect: Callable[..., None] | None = None
        self.after_run_files_before_root_report: Callable[..., None] | None = None
        self.after_root_report_before_return: Callable[..., None] | None = None
        self.last: _Outcome | None = None
        self._counter = 0

    # -- 設定

    def set(self, case_id: str, *, side: str | None = None, round: int | None = None, **values: Any) -> CaseBehavior:
        behavior = CaseBehavior(**values)
        self.behaviors[(side, round, case_id)] = behavior
        return behavior

    def behavior(self, side: str, round: int, case_id: str) -> CaseBehavior:
        for key in ((side, round, case_id), (side, None, case_id), (None, round, case_id), (None, None, case_id)):
            if key in self.behaviors:
                return self.behaviors[key]
        return CaseBehavior()

    def rc_for(self, side: str, round: int) -> int:
        value = self.rc.get(side, 0)
        if isinstance(value, Mapping):
            return int(value.get(round, 0))
        return int(value)

    def failure_sources(self, side: str, round: int) -> list[dict[str, str]]:
        return [dict(item) for item in self.sources.get((side, round), [])]

    # -- 效果

    def __call__(self, argv: list[str], env: Mapping[str, str]) -> None:
        parsed = _parse_functest_argv(argv)
        side = env.get("SW_STAGE3_SIDE") or "?"
        round_ = int(env.get("SW_STAGE3_ROUND") or 1)
        case_id = parsed.get("case")
        self.invocations.append({"side": side, "round": round_, "case": case_id, "argv": list(argv)})
        report_dir = parsed.get("report_dir")
        row = self.rows.get(case_id or "")
        found = (
            report_dir is not None
            and row is not None
            and row.get("suite") in BRIDGE_SUITES
            and (row.get("suite") != "l15-scenario" or parsed["scenarios"])
        )
        if not found:
            # 真實 func-test：找不到案例時印訊息、rc=1、不寫任何報告。
            self.last = _Outcome(rc=1, timed_out=False, elapsed_s=0.0)
            return
        assert case_id is not None and report_dir is not None
        behavior = self.behavior(side, round_, case_id)
        verdict = behavior.verdict
        if self.product_fail.get((side, round_)) == case_id:
            verdict = "FAIL"
        rc = behavior.rc if behavior.rc is not None else self.rc_for(side, round_)
        if behavior.timed_out and behavior.timed_out_after_runs is None:
            self.last = _Outcome(rc=-1, timed_out=True, elapsed_s=behavior.elapsed_s)
            return

        context = _context_from_env(env) if behavior.stage3_context is AUTO else behavior.stage3_context
        results: list[dict[str, Any]] = []
        timed_out_after_runs = behavior.timed_out_after_runs
        iteration_count = behavior.runs
        if timed_out_after_runs is not None:
            iteration_count = min(max(0, timed_out_after_runs), behavior.runs)
        run_indices = list(range(self.run_index_base, self.run_index_base + iteration_count))
        self._phase("before_command_effect", self.before_command_effect, argv, env, side, round_,
                    run_indices[0] if run_indices else None)
        for offset, run_index in enumerate(range(self.run_index_base, self.run_index_base + iteration_count)):
            verdict = behavior.verdicts[offset] if behavior.verdicts and offset < len(behavior.verdicts) else behavior.verdict
            if self.product_fail.get((side, round_)) == case_id:
                verdict = "FAIL"
            run_dir: Path | None = None
            if verdict != "SKIP":
                run_dir = self._write_run(
                    Path(report_dir), case_id, run_index, side=side, round_=round_, verdict=verdict,
                    behavior=behavior, parsed=parsed, env=env, context=context,
                )
            for reported in (behavior.report_case_ids or (case_id,)):
                results.append({
                    "case_id": reported,
                    "mode": "bridge",
                    "run_index": run_index,
                    "verdict": verdict,
                    "message": behavior.fail_reason if verdict == "FAIL" else "",
                    "evidence_dir": behavior.reported_evidence_dir or (str(run_dir) if run_dir is not None else None),
                    "comparison_verdict": verdict if verdict in {"PASS", "FAIL"} else None,
                    "gate_eligible": verdict == "PASS",
                })
        self._phase("after_run_files_before_root_report", self.after_run_files_before_root_report,
                    argv, env, side, round_, run_indices[-1] if run_indices else None)
        if behavior.write_report:
            report = {
                "schema_version": "func-test-report.v1",
                "started_at": "2026-12-01T00:00:00+00:00",
                "complete": bool(behavior.complete and timed_out_after_runs is None),
                "modes": {"bridge": {"runs": len(results)}},
                "independent_cases": 1,
                "results": results,
            }
            if isinstance(context, Mapping):
                report["stage3_context"] = dict(context)
            target = Path(report_dir) / "func-test-report.json"
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(json.dumps(report, ensure_ascii=False, sort_keys=True, indent=2) + "\n", encoding="utf-8")
        self._phase("after_root_report_before_return", self.after_root_report_before_return,
                    argv, env, side, round_, run_indices[-1] if run_indices else None)
        self.last = _Outcome(
            rc=-1 if timed_out_after_runs is not None else rc,
            timed_out=timed_out_after_runs is not None,
            elapsed_s=behavior.elapsed_s,
        )

    def _phase(self, phase, hook, argv, env, side, round_, run_index):
        call = {"phase": phase, "side": side, "round": round_, "run_index": run_index,
                "argv": list(argv), "env": dict(env)}
        self.phase_calls.append(call)
        if hook is not None:
            hook(phase, list(argv), env, side, round_, run_index)

    def _write_run(
        self,
        report_dir: Path,
        case_id: str,
        run_index: int,
        *,
        side: str,
        round_: int,
        verdict: str,
        behavior: CaseBehavior,
        parsed: Mapping[str, Any],
        env: Mapping[str, str],
        context: Any,
    ) -> Path:
        self._counter += 1
        run_id = hashlib.sha256(f"{side}:{round_}:{case_id}:{run_index}:{self._counter}".encode()).hexdigest()[:32]
        pid = self.pids.get(side, 4000)
        calls = [{"argv": ["daemon", "status"], "rc": 0, "response": {"ok": True, "pid": pid, "state": "READY"}}]
        run_dir = fakes_ab_diff.write_run(
            report_dir, case_id, side=side.lower(), runner="bridge", run_index=run_index,
            verdict=verdict, reason=behavior.fail_reason if verdict == "FAIL" else "fixture result", calls=calls,
            invariants=behavior.invariants,
            # 真實 func-test 不寫 release manifest 副本（由 adapter 在 run 結束後寫，BR-R1），報告寫在 root。
            release_manifest_copy=False, functest_report=False,
        )
        manifest = fakes_ab_diff.read_json(run_dir / "manifest.json")
        comparison = fakes_ab_diff.read_json(run_dir / "comparison.json")

        identity = behavior.identity or self.identity
        cli_path, daemon_argv, artifacts = _artifacts(identity, env, self.repo_root)
        if behavior.release_manifest_sha256 is not AUTO:
            artifacts["release_manifest_sha256"] = behavior.release_manifest_sha256
        if behavior.artifact_overrides:
            _merge(artifacts, behavior.artifact_overrides)
        deployed = _deployed(behavior, cli_path, daemon_argv)
        if deployed is not None:
            if behavior.daemon_live is not AUTO:
                deployed["daemon_live"] = json.loads(json.dumps(list(behavior.daemon_live)))
            elif ((behavior.deployed is AUTO or isinstance(behavior.deployed, Path))
                    and deployed.get("daemon_live") == []):
                # 旁載安裝（Path）只改變部署樹的量測；行程量測仍是本側 bundle 的 daemon。
                deployed["daemon_live"] = _live_rows(cli_path)
            artifacts["deployed_content"] = deployed
        manifest["artifacts"] = artifacts
        manifest["run_id"] = run_id
        comparison["run_id"] = run_id

        docker = parsed.get("dut_mode") == "docker"
        image = parsed.get("dut_image") if docker else None
        manifest["topology"] = "dut_in_container_daemon_native" if docker else "dut_local_process_daemon_native"
        manifest["dut"] = {
            "mode": "docker" if docker else "local-process",
            "image": image,
            "image_id": image if behavior.image_id is AUTO else behavior.image_id,
            "target_sha256": "7" * 64,
            "scenario_sha256": None,
            "seed": 0,
        }
        if isinstance(context, Mapping):
            manifest["stage3_context"] = dict(context)
        if docker and behavior.leave_container:
            self.containers.append(f"sw-dut-{run_id}-g1")

        # wire.ndjson 的 dut_generation 序列
        wire = b"".join(
            fakes_ab_diff._json_bytes({"dir": "TX", "dut_generation": generation, "bytes": 0})
            for generation in behavior.generations
        )
        (run_dir / "wire.ndjson").write_bytes(wire)
        wire_sha = hashlib.sha256(wire).hexdigest()
        manifest["evidence"]["wire"]["sha256"] = wire_sha
        comparison["integrity"]["wire_sha256"] = wire_sha
        comparison["integrity"]["wire_sha256_expected"] = wire_sha
        comparison["integrity"]["wire_records"] = len(behavior.generations)

        # cli.ndjson：真實 func-test 以 --socket 指向每案暫存 socket
        sockets = behavior.sockets or (f"/tmp/sw-ft-{run_id[:12]}/serialwrapd.sock",)
        rows = []
        for line in (run_dir / "cli.ndjson").read_text(encoding="utf-8").splitlines():
            record = json.loads(line)
            logical = list(record["argv"])[3:]
            record["argv"] = [cli_path, "--socket", sockets[0], *logical]
            rows.append(record)
        for extra in sockets[1:]:
            stdout = json.dumps({"ok": True, "pid": pid, "state": "READY"})
            rows.append({"argv": [cli_path, "--socket", extra, "daemon", "status"], "rc": 0, "stdout": stdout,
                         "stderr": "", **fakes_ab_diff.bridge_op_tags(len(rows), ["daemon", "status"], stdout)})
        cli_bytes = b"".join(fakes_ab_diff._json_bytes(record) for record in rows)
        (run_dir / "cli.ndjson").write_bytes(cli_bytes)
        manifest["evidence"]["cli_log"]["sha256"] = hashlib.sha256(cli_bytes).hexdigest()

        bridge_manifest = fakes_ab_diff._json_bytes({"closed_cleanly": bool(behavior.closed_cleanly),
                                                     "failure": behavior.bridge_failure})
        (run_dir / "bridge-manifest.json").write_bytes(bridge_manifest)
        manifest["bridge_manifest_sha256"] = hashlib.sha256(bridge_manifest).hexdigest()

        fakes_ab_diff.write_json(run_dir / "comparison.json", comparison)
        fakes_ab_diff.write_json(run_dir / "manifest.json", manifest)
        for rel in behavior.missing:
            target = run_dir / rel
            if target.is_dir():
                import shutil

                shutil.rmtree(target)
            elif target.exists():
                target.unlink()
        if verdict == "FAIL":
            self.sources.setdefault((side, round_), []).append({
                "side": side,
                "case": case_id,
                "source_ref": f"{case_id}/bridge/{run_index}/comparison.json",
                "reason": behavior.fail_reason,
            })
        return run_dir


def _parse_functest_argv(argv: Sequence[str]) -> dict[str, Any]:
    values: dict[str, Any] = {"scenarios": "--scenarios" in argv}
    flags = {"--report-dir": "report_dir", "--case": "case", "--dut-mode": "dut_mode", "--dut-image": "dut_image",
             "--mode": "mode", "--selftest-report": "selftest_report"}
    for index, token in enumerate(argv):
        if token in flags and index + 1 < len(argv):
            values[flags[token]] = argv[index + 1]
    return values


def _context_from_env(env: Mapping[str, str]) -> dict[str, Any] | None:
    path = env.get(CONTEXT_ENV)
    if not path:
        return None
    raw = Path(path).read_bytes()
    return {"sha256": hashlib.sha256(raw).hexdigest(), "context": json.loads(raw.decode("utf-8"))}


def _artifacts(identity: str, env: Mapping[str, str], repo_root: Path) -> tuple[str, list[str], dict[str, Any]]:
    if identity == "python_default":
        cli_path = str(repo_root / "serialwrap")
        daemon_argv = [sys.executable, str(repo_root / "serialwrapd.py")]
        return cli_path, daemon_argv, {
            "cli": {"path": cli_path, "sha256": _PYTHON_DEFAULT_CLI_SHA, "version_stdout": "serialwrap 0.5.1\n"},
            "daemon": {"argv": daemon_argv, "sha256": None, "implementation": "python",
                       "package_tree_sha256": "4" * 64, "repo_tree_sha256": "9" * 64},
            "release_manifest_sha256": None,
        }
    cli_path = env["SERIALWRAP_CLI_EXE"]
    daemon_path = env["SERIALWRAP_DAEMON_EXE"]
    daemon_argv = [daemon_path]
    release_manifest = Path(cli_path).parent.parent / "release-manifest.json"
    return cli_path, daemon_argv, {
        "cli": {"path": cli_path, "sha256": sha256_file(Path(cli_path)), "version_stdout": "serialwrap 1.0.0\n"},
        "daemon": {
            "argv": daemon_argv,
            "sha256": sha256_file(Path(daemon_path)) if Path(daemon_path).is_file() else None,
            # 真實 func-test：daemon argv 不含 serialwrapd.py／-m sw_core.daemon 一律記 rust（Python bundle launcher 亦然）
            "implementation": "rust",
            "package_tree_sha256": None,
            "repo_tree_sha256": None,
        },
        "release_manifest_sha256": sha256_file(release_manifest) if release_manifest.is_file() else None,
    }


def _deployed(behavior: CaseBehavior, cli_path: str, daemon_argv: list[str]) -> dict[str, Any] | None:
    from realhw import deployed_content

    if behavior.deployed is None:
        value = None
    elif isinstance(behavior.deployed, Mapping):
        value = json.loads(json.dumps(behavior.deployed))
    else:
        if isinstance(behavior.deployed, Path):
            install = behavior.deployed
            cli = install / "bin" / Path(cli_path).name
            daemon = [str(install / "bin" / Path(daemon_argv[0]).name)]
        else:
            cli = Path(cli_path)
            daemon = daemon_argv
        # 替身 bundle 一律是 POSIX 佈局（install = cli.parent.parent，無 current-release.json）。
        # 比照 tests/test_deployed_content.py 的 _pin_posix_layout，只在量測期間把 os.name 釘成 posix，
        # 讓 Windows CI 也量得到替身安裝樹；Windows 安裝佈局的量測屬 5B-4。
        with mock.patch.object(deployed_content.os, "name", "posix"):
            start = deployed_content.measure(cli, daemon_argv=daemon)
            end = deployed_content.measure(cli, daemon_argv=daemon)
        value = deployed_content.bracket(start, end, live=[])
    if behavior.deployed_patch is not None and value is not None:
        patched = behavior.deployed_patch(value)
        value = value if patched is None else patched
    return value


def _live_rows(cli_path: str) -> list[dict[str, Any]]:
    """本側 bundle 的 daemon 行程量測（真實 func-test 在 harness 啟動後量一次）；沒有 release manifest 時為空。"""
    install = Path(cli_path).parent.parent
    release_manifest = install / "release-manifest.json"
    if not release_manifest.is_file():
        return []
    return [fakes_ab_diff._bridge_live_row(fakes_ab_diff.read_json(release_manifest), str(install))]


def live_row(bundle_dir: Path | str, **overrides: Any) -> dict[str, Any]:
    """``bundle_dir`` 的 daemon 依其 release manifest 啟動時的一筆行程量測（同 ``_live_rows``）；``overrides`` 逐欄覆寫。"""
    bundle = Path(bundle_dir)
    row = fakes_ab_diff._bridge_live_row(fakes_ab_diff.read_json(bundle / "release-manifest.json"), str(bundle))
    return {**row, **overrides}


def launcher_row(bundle_dir: Path | str, **overrides: Any) -> dict[str, Any]:
    """image 為 ``bundle_dir`` 的 launcher 本身（路徑為 realpath、SHA 相符、在安裝目錄內、無量測錯誤）的一筆量測。"""
    bundle = Path(bundle_dir)
    launcher = fakes_ab_diff.read_json(bundle / "release-manifest.json")["components"]["daemon"]["launcher"]
    image = os.path.realpath(bundle / launcher["path"])
    return live_row(bundle, **{"image_path": image, "image_sha256": launcher["sha256"], "argv": [image], **overrides})


def _merge(target: dict[str, Any], overrides: Mapping[str, Any]) -> None:
    for key, value in overrides.items():
        current = target.get(key)
        if isinstance(current, dict) and isinstance(value, Mapping):
            _merge(current, value)
        else:
            target[key] = value


# ---------------------------------------------------------------- runner／probe 包裝


class RecordingProc(FakeProc):
    """記錄 terminate／kill 的程序替身。"""

    def __init__(self, owner: "SuitesRunner", argv: Sequence[str], *, env: Mapping[str, str] | None = None,
                 cwd: Path | None = None) -> None:
        super().__init__(argv, env=env, cwd=cwd)
        self._owner = owner

    def terminate(self) -> None:
        self._owner.calls.append({"kind": "terminate", "sub": "", "argv": list(self.argv), "pid": self.pid})
        super().terminate()

    def kill(self) -> None:
        self._owner.calls.append({"kind": "kill", "sub": "", "argv": list(self.argv), "pid": self.pid})
        super().kill()


RUN_OPTION_NAMES = frozenset({"stop_grace_s", "pass_fds"})


def _check_run_options(options: Mapping[str, Any]) -> None:
    """替身只接受 ``proc.run_cmd`` 已定義的收尾選項；其他名稱照一般函式的行為拒絕。"""
    unknown = sorted(set(options) - RUN_OPTION_NAMES)
    if unknown:
        raise TypeError(f"unexpected keyword argument {unknown[0]!r}")


class SuitesRunner(RecordingRunner):
    """``RecordingRunner`` 加上 func-test 退出碼、docker 查詢、Git 快照與 spawn 記錄。"""

    def __init__(self, functest: FunctestFake | None = None,
                 script: Mapping[str, list[dict[str, Any]]] | None = None,
                 *, git: GitSnapshot | None = None) -> None:
        super().__init__(script)
        self.functest = functest
        self.docker_rc = 0
        # 有 Git 快照時，git 呼叫照常記錄（kind="git"），回應改由快照產生。
        self.git = git
        if functest is not None:
            self.on("functest:", functest)

    def __call__(
        self,
        argv: Sequence[str],
        *,
        env: Mapping[str, str] | None = None,
        timeout: float | None = None,
        cwd: Path | None = None,
        bytes_output: bool = False,
        **options: Any,
    ) -> CmdResult:
        if self.functest is not None:
            self.functest.last = None
        _check_run_options(options)
        result = super().__call__(argv, env=env, timeout=timeout, cwd=cwd, bytes_output=bytes_output)
        kind = self.calls[-1]["kind"]
        if options:
            # T6-2 E：``proc.run_cmd`` 新增的收尾選項（``stop_grace_s``、``pass_fds``）只在呼叫端真的傳入時記錄，
            # 沒傳的呼叫不加鍵，既有以整筆呼叫紀錄比對的斷言不受影響。
            self.calls[-1]["options"] = dict(options)
        if kind == "functest" and self.functest is not None and self.functest.last is not None:
            outcome = self.functest.last
            out: Any = b"" if bytes_output else ""
            return CmdResult(rc=outcome.rc, stdout=out, stderr=out, elapsed_s=outcome.elapsed_s,
                             timed_out=outcome.timed_out)
        if kind == "docker":
            return self._docker(list(argv), bytes_output=bytes_output)
        if kind == "git" and self.git is not None:
            return self.git.answer(list(argv), bytes_output=bytes_output)
        return result

    def _docker(self, argv: list[str], *, bytes_output: bool) -> CmdResult:
        names: list[str] = []
        listing = "ps" in argv or ("container" in argv and ("ls" in argv or "list" in argv))
        if listing and self.functest is not None:
            patterns: list[str] = []
            for index, token in enumerate(argv):
                value = None
                if token == "--filter" and index + 1 < len(argv):
                    value = argv[index + 1]
                elif token.startswith("--filter="):
                    value = token.split("=", 1)[1]
                if value is not None and value.startswith("name="):
                    patterns.append(value[len("name="):])
            names = [name for name in self.functest.containers
                     if all(re.search(pattern, name) for pattern in patterns)]
        stdout = "".join(f"{name}\n" for name in names)
        out: Any = stdout.encode("utf-8") if bytes_output else stdout
        err: Any = b"" if bytes_output else ""
        return CmdResult(rc=self.docker_rc, stdout=out, stderr=err, elapsed_s=0.0, timed_out=False)

    def spawn(self, argv: Sequence[str], *, env: Mapping[str, str] | None = None,
              cwd: Path | None = None) -> RecordingProc:
        proc = RecordingProc(self, argv, env=env, cwd=cwd)
        self.calls.append({"kind": "spawn", "sub": "", "argv": list(argv), "env": dict(env or {}), "pid": proc.pid,
                           "side": (env or {}).get("SW_STAGE3_SIDE"), "round": (env or {}).get("SW_STAGE3_ROUND")})
        return proc

    def functest_calls(self) -> list[dict[str, Any]]:
        return [call for call in self.calls if call["kind"] == "functest"]


class RecordingProbe(fakes.FakeProbe):
    """記錄 ``pids_by_exe``／``scan_by_exe`` 收到的完整 match_paths（``scan_by_exe`` 的 not_before 見 ``scan_not_before``）。"""

    def __init__(self, **kwargs: Any) -> None:
        super().__init__(**kwargs)
        self.match_paths: list[tuple[str, ...]] = []

    def pids_by_exe(self, match_paths: Sequence[str]) -> tuple[int, ...] | None:
        self.match_paths.append(tuple(match_paths))
        return super().pids_by_exe(match_paths)

    def scan_by_exe(self, match_paths: Sequence[str], *, not_before: int | None, image_checked: bool = False) -> Any:
        self.match_paths.append(tuple(match_paths))
        return super().scan_by_exe(match_paths, not_before=not_before, image_checked=image_checked)


# ---------------------------------------------------------------- Task 6 用的整體環境


@dataclass
class AbEnv:
    """``ab_env`` 的回傳值；屬性名依 plan 10 Task 5B Files 段。"""

    root: Path
    repo: Path
    manifest: Path
    m: Any
    runner: SuitesRunner
    functest: FunctestFake
    a_daemon_pid: int
    b_daemon_pid: int
    product_fail_case: str | None = None
    denominator: str = "full"
    tool_revision: str = TOOL_REVISION
    template_repo: Path | None = None
    _instances: dict[tuple[str, int], dut_state.Instance] = field(default_factory=dict)

    def recorded(self) -> list[dict[str, Any]]:
        return list(self.runner.calls)

    @contextlib.contextmanager
    def frozen_checks(self) -> Iterator[None]:
        """只在 context 內讓 ``verify_frozen`` 能在假 repo 通過。

        - T1 seed 讀取器（``required_cases._git_show``）：``full`` 用 ``stage3_fakes`` 釘定 blob SHA 的公開附件；
          ``fixture-small`` 讀假 repo 內已改寫的附件。
        - T3 執行中工具身分（``ab_manifest._executing_tools_identity``）：指向假 repo 的 ``tools/stage3``。
        Git 本身由 ``runner.git`` 的快照回答。離開 context 即還原，不影響其他測試。
        """
        from tools.stage3 import required_cases

        seed_reader = _fixture_seed_reader if self.denominator == "fixture-small" else fakes._seed_source_reader
        repo = self.repo.resolve()

        def identity() -> tuple[Path, str | None]:
            try:
                digest = ab_manifest._tree_sha256(repo / "tools" / "stage3")
            except (OSError, HarnessError):
                digest = None
            return repo, digest

        with mock.patch.object(required_cases, "_git_show",
                               lambda root, revision, repo_path: seed_reader(root, revision, repo_path)), \
                mock.patch.object(ab_manifest, "_executing_tools_identity", identity):
            yield

    def failure_sources(self, side: str, round: int) -> list[dict[str, str]]:
        return self.functest.failure_sources(side, round)

    def side(self, label: str) -> Any:
        return next(side for side in self.m.sides if side.label == label)

    def instance(self, label: str, round: int = 1) -> dut_state.Instance:
        key = (label, round)
        if key not in self._instances:
            self._instances[key] = make_instance(self.m, self.side(label), round=round, base_dir=self.root / "out")
        return self._instances[key]

    def expected_trees(self, label: str) -> dict[str, str]:
        return expected_trees(self.side(label))

    def isolated(self, root: Path) -> "AbEnv":
        """從不可變 repo 範本建立本測試格專用的磁碟與可變替身。"""
        root = Path(root)
        repo = root / "repo"
        source = self.template_repo or self.repo
        shutil.copytree(source, repo, symlinks=True)
        manifest = repo / self.manifest.relative_to(self.repo)
        m = ab_manifest.load_manifest(manifest, repo_root=repo)
        source_fake = self.functest
        functest = FunctestFake(
            repo,
            identity=source_fake.identity,
            rc=source_fake.rc,
            product_fail=source_fake.product_fail,
            pids=source_fake.pids,
            run_index_base=source_fake.run_index_base,
        )
        git = GitSnapshot(repo, repo_snapshot(repo), contract_revision=m.contract_revision,
                          tool_revision=self.tool_revision)
        runner = SuitesRunner(functest, git=git)
        return AbEnv(
            root=root,
            repo=repo,
            manifest=manifest,
            m=m,
            runner=runner,
            functest=functest,
            a_daemon_pid=self.a_daemon_pid,
            b_daemon_pid=self.b_daemon_pid,
            product_fail_case=self.product_fail_case,
            denominator=self.denominator,
            tool_revision=self.tool_revision,
            template_repo=source,
        )


_LAYER_ENV_BUILDERS: dict[str, Callable[..., AbEnv]] = {}


@contextlib.contextmanager
def layer_env_builder(layer: str, builder: Callable[..., AbEnv]) -> Iterator[None]:
    """只在 context 內把 ``ab_env(layer=...)`` 接到外部替身（U10：5B-3 的 l2／l3 由 ``fakes_suites_l23`` 注入）。

    離開 context 即移除該層註冊，不影響同一行程的其他測試；同一層不得重複註冊。
    """
    if layer == "l1.5":
        raise ValueError("l1.5 由本檔直接處理，不經註冊")
    if layer in _LAYER_ENV_BUILDERS:
        raise ValueError(f"layer 已註冊：{layer!r}")
    _LAYER_ENV_BUILDERS[layer] = builder
    try:
        yield
    finally:
        _LAYER_ENV_BUILDERS.pop(layer, None)


def _product_fail_case(repo: Path, case_ids: Sequence[str]) -> str | None:
    rows = case_rows(repo)
    for case_id in sorted(case_ids):
        row = rows.get(case_id) or {}
        if (row.get("suite") in BRIDGE_SUITES and row.get("expected") == "PASS"
                and not row.get("sentinel") and not row.get("behavior_changes")):
            return case_id
    return None


def ab_env(
    root: Path,
    *,
    layer: str = "l1.5",
    a_functest_rc: int | Mapping[int, int] = 0,
    b_functest_rc: int | Mapping[int, int] = 0,
    b_product_fail_rounds: Iterable[int] = (),
    acceptance_state: str = "current",
    functest_identity: str = "per_env",
    a_pid: int = 4101,
    b_pid: int = 4202,
    denominator: str = "full",
    **manifest_overrides: Any,
) -> AbEnv:
    """建 manifest 與 ``SuitesRunner``；rc 參數只控制退出碼，``b_product_fail_rounds`` 才產生 B 側逐案 FAIL。

    5B-1 只支援 ``layer="l1.5"``。manifest_overrides 以 dotted key 傳給 ``write_ab_manifest``；
    例如 ``**{"case_ids": [...]}`` 縮小案例集合（預設為 T1 鎖的完整出口集合）。
    ``denominator="fixture-small"``（Task 6）只在假 repo 把分母縮成 ``SMALL_DENOMINATOR_CASES``；
    建好後以當下假 repo 的位元組作為 Git 快照（``runner.git``），``verify_frozen`` 需在 ``env.frozen_checks()`` 內呼叫。

    l2／l3（5B-3）的替身在 ``tests/fakes_suites_l23.py``，以 ``layer_env_builder`` 註冊後才可用（U10 模式，
    本檔不 import 該檔）；未註冊時照舊 ``NotImplementedError("5B-3")``。
    """
    if layer != "l1.5":
        builder = _LAYER_ENV_BUILDERS.get(layer)
        if builder is None:
            raise NotImplementedError("5B-3")
        return builder(root, layer=layer, a_pid=a_pid, b_pid=b_pid, acceptance_state=acceptance_state,
                       denominator=denominator, **manifest_overrides)
    root = Path(root)
    repo = root / "repo"
    overrides = dict(manifest_overrides)
    case_ids = overrides.pop("case_ids", None)
    path, m = l15_manifest(repo, case_ids=case_ids, acceptance_state=acceptance_state,
                           denominator=denominator, **overrides)
    fail_case = _product_fail_case(repo, m.case_ids)
    product_fail = {("B", int(round_)): fail_case for round_ in b_product_fail_rounds if fail_case is not None}
    functest = FunctestFake(
        repo,
        identity=functest_identity,
        rc={"A": a_functest_rc, "B": b_functest_rc},
        product_fail=product_fail,
        pids={"A": a_pid, "B": b_pid},
    )
    git = GitSnapshot(repo, repo_snapshot(repo), contract_revision=m.contract_revision)
    runner = SuitesRunner(functest, git=git)
    return AbEnv(
        root=root,
        repo=repo,
        manifest=path,
        m=m,
        runner=runner,
        functest=functest,
        a_daemon_pid=a_pid,
        b_daemon_pid=b_pid,
        product_fail_case=fail_case,
        denominator=denominator,
        tool_revision=git.tool_revision,
        template_repo=repo,
    )


__all__ = [
    "AUTO",
    "AbEnv",
    "BRIDGE_CASES",
    "BRIDGE_SUITES",
    "CONTEXT_ENV",
    "CaseBehavior",
    "DOCKER_IMAGE",
    "DOCKER_IMAGE_ID",
    "DENOMINATORS",
    "FunctestFake",
    "GitSnapshot",
    "INVARIANT_COVER_CASES",
    "PLAIN_CASE",
    "REBOOT_CASE",
    "RecordingProbe",
    "SMALL_DENOMINATOR_CASES",
    "SuitesRunner",
    "TOOL_REVISION",
    "ab_env",
    "case_rows",
    "cases_with_suite",
    "expected_trees",
    "l15_manifest",
    "launcher_row",
    "layer_env_builder",
    "layer_manifest",
    "live_row",
    "make_instance",
    "repo_snapshot",
    "shrink_l15_denominator",
    "sideloaded_install",
]
