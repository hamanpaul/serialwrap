# tests/test_stage3_suites_blackbox.py
"""P9-T5B 子 PR 5B-2：contract-blackbox adapter 的替身驅動紅燈測試（第二批，adapter 與合併）。

依據 design-5b2 §1～§4（行為規格）、§3（紅燈表）、U1／U5～U14，以及 design-newwork §7.2／§7.3／§7.5
（本批範圍）與 s3 裁決「5B-2 開工設計對照」「5B-2 實測後的四項擁有者裁決」：

- 每案一個 pytest session（argv、env、cwd、timeout）；nodeid 取 ``cases.yaml`` 的 ``source_ref``，不套 L1 selector；
  參數化案例以基底 nodeid 執行，收集到的變體全部歸該案（U1、U14、§7.3）；
- 判定依保存的 ``source/l1-results.json``，不依 rc（§4.5）；run 目錄與五個來源檔（§4.4～§4.7）；
- 身分兩種視圖：envelope 取自 release manifest 複本，T5B identity 列取自報告的部署內容量測（U12）；
- 平台、``extra_args``、共用期限、例外收斂與多 runner 合併（U6、U11）；
- endpoints.json 的 ``ephemeral.endpoints`` 擴及 contract-blackbox 的 CLI 觀測（§4.7）；
- plan 1937／1938 的 contract-blackbox 版（只寫 5B-2 範圍的情境）。

第三批（design-newwork §7.4）補上：``invariants: []``（U4 已定，SPEC-GAP）、零 CLI 案寫出 0 位元組觀測檔（U2 已定：
adapter 不判斷零觀測，交給 T7B）、參數化案例折疊成單一 verdict（§7.3）。
N1a 補上「宣告根」情境（§7.4）。Stage 3 N3（design-newwork §4.2 NA-10～NA-13、§4.3、§4.4 檔案欄為 BB 的 9 列、
§7.4「延到後續 PR」的 N3 列）補上：A（baseline）側對 ``not_applicable.a_side``、兩側對 ``both_sides`` 清單案不啟動
pytest、改寫 NOT_APPLICABLE 紀錄；NA 案沒有身分列；G1 的 A/B（草稿規則）與 B/B 兩條串接。plan 1937 的
contract-blackbox 版加 NA 與 verdict-only 情境。Stage 3 D-PR1（機制設計 r4 DP-1、DP-6、DP-10）把清單遷移到處置表：
NA 依 ``m.tools`` 以單檔項目凍結的 ``contracts/stage3_case_disposition.yaml``（a_side → NA_A、both_sides → NA_BOTH），
紀錄改為 v2（處置碼＋處置檔 SHA）；比較器以 repo 處置表取 Linux L1.5 的處置子集。
adapter 不依賴 ``SW_STAGE3_CLI_LOG`` 的寫入端（由 ``tests/test_stage3_suites_blackbox_producers.py`` 釘住）；
本檔以 ``fakes_suites_blackbox`` 替身代寫 pytest 子行程的三個原始檔。

本檔為 core_portable、memory_only：只用替身與暫存檔，不啟動 pytest、daemon、PTY 或 docker。
``tools.stage3.suites.contract_blackbox`` 一律在函式內延遲 import，使紅燈為每個測試各自的失敗。
``test_fakes_suites_blackbox_*`` 為替身自檢，不依賴被測模組（刻意為綠燈）。
"""
from __future__ import annotations

import dataclasses
import hashlib
import importlib
import json
import shutil
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
import yaml

from fakes_yaml import cached_yaml  # noqa: F401 - 匯入即啟用 YAML 解析快取（issue 516）
import fakes_ab_diff
import fakes_disposition as fd
import fakes_suites as fs
import fakes_suites_blackbox as fb
import stage3_fakes
from tools.stage3 import ab_manifest, ab_verdict
from tools.stage3.ab_diff import diff_l15, load_case_runs

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parents[1]
RULES_PATH = REPO_ROOT / "contracts" / "ab_normalization.yaml"
NOW = "2026-12-11T00:00:00+00:00"
PLAIN = fs.PLAIN_CASE          # func-test 案（bridge）
BB = fb.PLAIN_BB               # contract-blackbox 案
BB2 = fb.SECOND_BB
BB3 = fb.THIRD_BB
MATRIX = fb.MATRIX_BB
A_SIDE = fb.A_SIDE_BB          # 處置 NA_A（原 l15_case_scope.not_applicable.a_side，N3）
BOTH = fb.BOTH_SIDES_BB        # 處置 NA_BOTH（原 not_applicable.both_sides，U2，#9）
VO = fb.VERDICT_ONLY_BB        # 處置 VERDICT_ONLY（原 verdict_only，零 CLI）
SOURCE_FILES = (
    "source/cli-observations.ndjson",
    "source/invariant-evidence.json",
    "source/junit.xml",
    "source/l1-results.json",
    "source/release-manifest.json",
)


# ---------------------------------------------------------------- 共用工具


def _suites() -> Any:
    return importlib.import_module("tools.stage3.suites")


def _adapter() -> Any:
    """被測的 adapter 模組（5B-2 新增）；每個測試都經由此延遲 import。"""
    return importlib.import_module("tools.stage3.suites.contract_blackbox")


class Clock:
    """由替身效果函式推進的時鐘：不釘死 clock 被讀取的次數。"""

    def __init__(self, value: float = 0.0) -> None:
        self.value = float(value)

    def __call__(self) -> float:
        return self.value

    def advance(self, seconds: float) -> None:
        self.value += seconds


@dataclasses.dataclass
class Ctx:
    tmp: Path
    m: Any
    runner: fb.BlackboxRunner
    bb: fb.BlackboxFake
    ft: fs.FunctestFake
    _insts: dict[tuple[str, int], Any] = dataclasses.field(default_factory=dict)

    def side(self, label: str) -> Any:
        return next(side for side in self.m.sides if side.label == label)

    def inst(self, label: str, round: int = 1) -> Any:
        key = (label, round)
        if key not in self._insts:
            self._insts[key] = fs.make_instance(self.m, self.side(label), round=round, base_dir=self.tmp / "out")
        return self._insts[key]

    def run(self, label: str, *, round: int = 1, probe: Any = None, m: Any = None, **extra: Any) -> tuple[Any, Any]:
        _adapter()
        inst = self.inst(label, round)
        manifest = self.m if m is None else m
        result = _suites().run_side(
            manifest, self.side(label), inst, run=self.runner, spawn=self.runner.spawn, now=lambda: NOW,
            probe=probe if probe is not None else fs.RecordingProbe(), **extra,
        )
        return inst, result

    def verify(self, label: str, result: Any) -> list[str]:
        return _suites().verify_run_identity(
            self.m, self.side(label), result, expected_trees=fs.expected_trees(self.side(label)))

    def run_dir(self, inst: Any, case_id: str) -> Path:
        return fb.run_dir(inst.report_dir, case_id)

    def calls_for(self, case_id: str) -> list[dict[str, Any]]:
        node = fb.source_ref_of(case_id, self.m.repo_root)
        return [call for call in self.runner.pytest_calls() if fb.pytest_nodeids(call["argv"]) == [node]]


_TEMPLATES: dict[str, Path] = {}


@pytest.fixture
def make_ctx(tmp_path: Path, tmp_path_factory: pytest.TempPathFactory):
    counter = [0]

    def build(*, case_ids: tuple[str, ...] | None = (BB,), **overrides: Any) -> Ctx:
        counter[0] += 1
        ids = None if case_ids is None else tuple(case_ids)
        key = repr((ids, sorted(overrides.items())))
        if key not in _TEMPLATES:
            template = tmp_path_factory.mktemp("bb-template") / "repo"
            # D-PR1：遷移前 NA 清單隨凍結的規則檔一律生效；遷移後等價於凍結處置檔複本。
            fb.blackbox_manifest(template, case_ids=None if ids is None else list(ids), freeze_disposition=True,
                                 **overrides)
            _TEMPLATES[key] = template
        base = tmp_path / f"w{counter[0]}"
        repo = base / "repo"
        shutil.copytree(_TEMPLATES[key], repo)
        m = ab_manifest.load_manifest(repo / "ab-manifest.json", repo_root=repo)
        runner, blackbox, functest = fb.combined_runner(repo)
        return Ctx(tmp=base, m=m, runner=runner, bb=blackbox, ft=functest)
    return build


def _has_note(result: Any, fragment: str) -> bool:
    return any(fragment in str(note) for note in result.notes)


def _note_for(result: Any, case_id: str, fragment: str) -> bool:
    return any(case_id in str(note) and fragment in str(note) for note in result.notes)


def _with_suite(m: Any, **values: Any) -> Any:
    return dataclasses.replace(m, suite=dataclasses.replace(m.suite, **values))


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _json(path: Path) -> dict[str, Any]:
    return json.loads(path.read_bytes().decode("utf-8"))


def _endpoints(inst: Any) -> dict[str, Any]:
    return _json(inst.report_dir / "endpoints.json")


_REPO_DISPOSITION: list[Any] = []


def _repo_disposition() -> Any:
    """repo 處置檔經唯一 loader 讀出（D-PR1 DP-7：比較器以 (exit, platform) 取處置子集，取代 l15_case_scope）。"""
    if not _REPO_DISPOSITION:
        mod = importlib.import_module("tools.stage3.disposition")
        _REPO_DISPOSITION.append(
            mod.load_disposition(fb.REPO_DISPOSITION, lock=fd.load_lock(), case_runners=fd.case_runners()))
    return _REPO_DISPOSITION[0]


def _disposition_kwargs() -> dict[str, Any]:
    return {"disposition": _repo_disposition(), "exit_id": fb.LINUX_EXIT, "platform": "linux"}


def _diff(a_dir: Path, b_dir: Path, required: set[str]) -> dict[str, Any]:
    return diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids=required,
                    rules_path=RULES_PATH, **_disposition_kwargs())


def _problems(result: dict[str, Any], side: str = "b") -> list[str]:
    """T7B ``integrity_problems`` 依側別（``a``／``b``）分組。"""
    return [str(problem) for problem in result["integrity_problems"][side]]


def _pass(ctx: Ctx, label: str = "B", **kwargs: Any) -> tuple[Any, Any]:
    """正向基準：adapter 已接上、本側全部通過。每個 fail-closed 測試先過這一關，避免假綠。"""
    inst, result = ctx.run(label, **kwargs)
    assert result.status == "PASS", result.notes
    assert not _has_note(result, "unsupported runner")
    return inst, result


# ---------------------------------------------------------------- 替身自檢（不依賴被測模組，刻意為綠燈）


def test_fakes_suites_blackbox_source_refs_are_unique_and_selector_gap():
    ids = fb.blackbox_case_ids()
    assert len(ids) == 57
    refs = [fb.source_ref_of(case_id) for case_id in ids]
    assert len(set(refs)) == len(refs), "每案 source_ref 必須唯一，nodeid → case 才能反查"
    assert set(fb.OUTSIDE_SELECTOR) <= set(ids)
    assert fb.MATRIX_BB in ids and "[" not in fb.source_ref_of(fb.MATRIX_BB)
    assert all(ref.startswith("tests/contract_blackbox/") for ref in refs)


def test_fakes_suites_blackbox_manifest_freezes_test_code(make_ctx):
    ctx = make_ctx()
    frozen = {item.path for item in ctx.m.tools}
    assert {"tools/stage3", *fb.BLACKBOX_TOOL_TREES, *fb.BLACKBOX_TOOL_FILES} <= frozen
    # N3（design-newwork §4.1 第 3 點）：規則檔以單檔項目凍結，內容是 repo 規則檔的位元組複本。
    rules_items = [item for item in ctx.m.tools if item.path == fb.RULES_REL]
    assert len(rules_items) == 1 and isinstance(rules_items[0], ab_manifest.FrozenFile)
    copied = Path(ctx.m.repo_root) / fb.RULES_REL
    assert copied.read_bytes() == RULES_PATH.read_bytes()
    assert rules_items[0].sha256 == _sha256(copied.read_bytes())
    # D-PR1（DP-1）：處置檔同樣以單檔項目凍結，內容是 repo 處置檔的位元組複本，所以假 repo 的處置與 repo 相同；
    # 具名常數確實是對應的處置碼（自 l15_case_scope 的 a_side／both_sides／verdict_only 遷移）。
    disposition_items = [item for item in ctx.m.tools if item.path == fb.DISPOSITION_REL]
    assert len(disposition_items) == 1 and isinstance(disposition_items[0], ab_manifest.FrozenFile)
    copied_disposition = Path(ctx.m.repo_root) / fb.DISPOSITION_REL
    assert copied_disposition.read_bytes() == fb.REPO_DISPOSITION.read_bytes()
    assert disposition_items[0].sha256 == _sha256(copied_disposition.read_bytes())
    codes = fb.disposition_codes(copied_disposition)
    assert codes == fb.disposition_codes(fb.REPO_DISPOSITION)
    assert codes[A_SIDE] == fd.NA_A
    assert codes[BOTH] == fd.NA_BOTH
    assert codes[VO] == fd.VERDICT_ONLY
    assert {A_SIDE, BOTH, VO} <= set(fb.blackbox_case_ids())


def test_fakes_suites_blackbox_effect_writes_the_three_raw_files(make_ctx):
    """不經 adapter 直接驅動替身：只寫 pytest 子行程會寫的三個檔，形狀符合 l1-results.v1。"""
    jsonschema = pytest.importorskip("jsonschema")
    schema = json.loads((REPO_ROOT / "tests" / "acceptance" / "l1_results.schema.json").read_text(encoding="utf-8"))
    ctx = make_ctx(case_ids=(MATRIX,))
    inst = ctx.inst("B")
    source = inst.report_dir / MATRIX / "contract-blackbox" / "1" / "source"
    context_path = (ctx.m.repo_root / ctx.m.candidate_context.path).resolve()
    env = dict(inst.env)
    env.update({fb.CONTEXT_ENV: str(context_path), fb.REPORT_ENV: str(source / "l1-results.json"),
                fb.CLI_LOG_ENV: str(source / "cli-observations.ndjson")})
    node = fb.source_ref_of(MATRIX, ctx.m.repo_root)
    result = ctx.runner([sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider",
                         "--junitxml", str(source / "junit.xml"), node], env=env, timeout=60)
    assert result.rc == 0 and not result.timed_out
    assert sorted(path.name for path in source.iterdir()) == ["cli-observations.ndjson", "junit.xml", "l1-results.json"]
    report = _json(source / "l1-results.json")
    jsonschema.Draft202012Validator(schema).validate(report)
    assert report["collected"] == [f"{node}[{v}]" for v in fb.DEFAULT_VARIANTS[MATRIX]]
    assert [row["nodeid"] for row in report["results"]] == report["collected"]
    assert report["stage3_context"]["sha256"] == ctx.m.candidate_context.sha256
    assert report["deployed_content"]["start"]["error"] is None
    rows = [json.loads(line) for line in (source / "cli-observations.ndjson").read_text(encoding="utf-8").splitlines()]
    assert [row["call_index"] for row in rows] == [0] and set(rows[0]) == {"call_index", "argv", "rc", "stdout"}


# ---------------------------------------------------------------- 1. 每案一個 pytest session


def test_blackbox_one_pytest_session_per_case(make_ctx):
    ctx = make_ctx(case_ids=(BB, BB2, BB3))
    inst = ctx.inst("B")
    env_before = dict(inst.env)
    _, result = _pass(ctx)

    calls = ctx.runner.pytest_calls()
    assert len(calls) == 3
    assert [fb.pytest_nodeids(call["argv"]) for call in calls] == [
        [fb.source_ref_of(case_id, ctx.m.repo_root)] for case_id in ctx.m.case_ids]
    context_path = str((Path(ctx.m.repo_root) / ctx.m.candidate_context.path).resolve())
    for case_id, call in zip(ctx.m.case_ids, calls):
        run = (inst.report_dir.resolve() / case_id / "contract-blackbox" / "1")
        argv = call["argv"]
        assert argv[:3] == [sys.executable, "-m", "pytest"]
        rest = argv[3:]
        for banned in ("-m", "-k", "--confcutdir", "-x"):
            assert banned not in rest, banned
        assert "-q" in rest and "no:cacheprovider" in rest
        assert fb.flag_value(argv, "--junitxml") == str(run / "source" / "junit.xml")
        assert Path(call["cwd"]).resolve() == Path(ctx.m.repo_root).resolve()
        env = call["env"]
        for key in ("SERIALWRAP_CLI_EXE", "SERIALWRAP_DAEMON_EXE", "SERIALWRAP_AB_LABEL", "SW_STAGE3_SIDE"):
            assert env[key] == inst.env[key], key
        assert env[fb.CONTEXT_ENV] == context_path and Path(env[fb.CONTEXT_ENV]).is_absolute()
        assert env[fb.REPORT_ENV] == str(run / "source" / "l1-results.json")
        assert env[fb.CLI_LOG_ENV] == str(run / "source" / "cli-observations.ndjson")
        assert Path(env[fb.REPORT_ENV]).is_absolute() and Path(env[fb.CLI_LOG_ENV]).is_absolute()
    assert dict(inst.env) == env_before
    for key in (fb.CONTEXT_ENV, fb.REPORT_ENV, fb.CLI_LOG_ENV):
        assert key not in inst.env, "inst.env 本身不得被修改"
    assert result.rc == 0


def test_blackbox_pytest_timeout_is_suite_remaining(make_ctx):
    ctx = make_ctx(case_ids=(BB, BB2, BB3))
    for case_id in ctx.m.case_ids:
        ctx.bb.set(case_id, elapsed_s=2.0)
    _, result = _pass(ctx, "A", m=_with_suite(ctx.m, timeout_s=10.0), clock=lambda: 0.0)
    assert [call["timeout"] for call in ctx.runner.pytest_calls()] == [10.0, 8.0, 6.0]
    assert result.rc == 0


# ---------------------------------------------------------------- 2. 不套 L1 selector 的 nodeid


def test_blackbox_selects_nodeid_outside_l1_selector(make_ctx):
    ctx = make_ctx(case_ids=(*fb.OUTSIDE_SELECTOR, MATRIX))
    inst, result = _pass(ctx)
    by_case = {}
    for case_id in ctx.m.case_ids:
        calls = ctx.calls_for(case_id)
        assert len(calls) == 1, case_id
        by_case[case_id] = calls[0]
        assert fb.pytest_nodeids(calls[0]["argv"]) == [fb.source_ref_of(case_id, ctx.m.repo_root)]
        assert "-m" not in calls[0]["argv"][3:] and "-k" not in calls[0]["argv"][3:]
    # 參數化案例：以基底 nodeid 執行（不帶 [變體]），收集到的變體全部歸該案。
    assert "[" not in fb.pytest_nodeids(by_case[MATRIX]["argv"])[0]
    report = _json(fb.run_dir(inst.report_dir, MATRIX) / "source" / "l1-results.json")
    assert len(report["collected"]) == len(fb.DEFAULT_VARIANTS[MATRIX]) > 1
    assert result.rc == 0


# ---------------------------------------------------------------- 3. case_map 與 case_results


def test_blackbox_case_map_and_case_results(make_ctx):
    ctx = make_ctx(case_ids=(BB, MATRIX))
    inst, _ = _pass(ctx)
    for case_id in ctx.m.case_ids:
        run = fb.run_dir(inst.report_dir, case_id)
        envelope = fb.read_envelope(inst.report_dir, case_id)
        raw = _json(run / "source" / "l1-results.json")
        assert envelope["case_map"] == {"path": ctx.m.case_list.path, "sha256": ctx.m.case_list.sha256}
        assert envelope["case_results"] == [
            {"nodeid": nodeid,
             "source_ref": f"{case_id}/contract-blackbox/1/source/l1-results.json#results[{index}]"}
            for index, nodeid in enumerate(raw["collected"])]
        assert [row["nodeid"] for row in raw["results"]] == raw["collected"]
    assert len(fb.read_envelope(inst.report_dir, MATRIX)["case_results"]) == len(fb.DEFAULT_VARIANTS[MATRIX])


# ---------------------------------------------------------------- 4. 判定依 l1-results，不依 rc

_FOREIGN = "tests/contract_blackbox/test_other.py::test_not_this_case"


def _report_patch(**values: Any):
    def patch(report: dict[str, Any]) -> None:
        report.update(values)
    return patch


@pytest.mark.parametrize(
    "behavior, expected, note",
    [
        ({}, "PASS", None),
        ({"outcomes": ("failed",)}, "FAIL", None),
        ({"rc": 1, "exit_code": 0}, "INFRA_ERROR", None),                       # rc=1、全 passed
        ({"rc": 0, "exit_code": 1}, "INFRA_ERROR", None),                       # rc 與報告 exit_code 不同
        ({"outcomes": ("skipped",)}, "INFRA_ERROR", "required case skipped: {case}"),
        ({"outcomes": ("error",)}, "INFRA_ERROR", None),
        ({"outcomes": ("xfailed",)}, "INFRA_ERROR", None),
        ({"outcomes": ("xpassed",)}, "INFRA_ERROR", None),
        ({"outcomes": (None,)}, "INFRA_ERROR", None),                           # collected 了但沒有結果列
        ({"write_report": False}, "INFRA_ERROR", None),
        ({"finished": False}, "INFRA_ERROR", None),
        ({"report_patch": _report_patch(schema_version=1)}, "INFRA_ERROR", None),
        ({"report_patch": _report_patch(format="l1-results.v0")}, "INFRA_ERROR", None),
        ({"report_patch": _report_patch(runner="cargo")}, "INFRA_ERROR", None),
        ({"collected": (), "outcomes": ()}, "INFRA_ERROR", None),
        ({"collected": (_FOREIGN,)}, "INFRA_ERROR", None),                      # collected 含非本案 nodeid
        ({"deselected": (_FOREIGN,)}, "INFRA_ERROR", None),
        ({"timed_out": True}, "INFRA_ERROR", None),
    ],
    ids=["pass", "fail", "rc1-all-passed", "rc-differs-from-report", "skipped", "error", "xfailed", "xpassed",
         "no-result-row", "report-missing", "unfinished", "schema-version", "format", "runner",
         "collected-empty", "collected-foreign", "deselected", "timeout"],
)
def test_blackbox_verdict_from_l1_results_not_rc(make_ctx, behavior, expected, note):
    ctx = make_ctx()
    ctx.bb.set(BB, **behavior)
    inst, result = ctx.run("B")
    assert result.status == expected, result.notes
    assert not _has_note(result, "unsupported runner")
    if expected == "INFRA_ERROR":
        assert result.notes
    if note is not None:
        assert _has_note(result, note.format(case=BB))
    if expected in {"PASS", "FAIL"}:
        envelope = fb.read_envelope(inst.report_dir, BB)
        assert envelope["verdict"] == expected
        assert envelope["completion"] == {"status": "completed", "finished": True,
                                          "exit_code": 0 if expected == "PASS" else 1}
        assert result.rc == (0 if expected == "PASS" else 1)


@pytest.mark.parametrize("other", [{"outcomes": ("skipped",)}, {"write_report": False}, {"timed_out": True}],
                         ids=["other-skipped", "other-report-missing", "other-timeout"])
def test_blackbox_verified_fail_survives_other_infra(make_ctx, other):
    ctx = make_ctx(case_ids=(BB, BB2))
    first, second = ctx.m.case_ids
    ctx.bb.set(first, outcomes=("failed",))
    ctx.bb.set(second, **other)
    _, result = ctx.run("B")
    assert result.status == "FAIL", result.notes
    assert not _has_note(result, "unsupported runner")
    assert result.notes, "其他案的 INFRA 仍須留下 notes"


# ---------------------------------------------------------------- 5. run 目錄版面與來源檔雜湊


def test_blackbox_run_dir_layout_and_source_hashes(make_ctx):
    ctx = make_ctx(case_ids=(BB, BB2))
    inst, _ = _pass(ctx)
    case_runs = load_case_runs(inst.report_dir)
    assert set(case_runs) == set(ctx.m.case_ids)
    for case_id in ctx.m.case_ids:
        runner_root = inst.report_dir / case_id / "contract-blackbox"
        assert sorted(path.name for path in runner_root.iterdir()) == ["1"]
        assert [path.parent.name for path in case_runs[case_id]] == ["contract-blackbox"]
        assert [path.name for path in case_runs[case_id]] == ["1"]
        run = runner_root / "1"
        for forbidden in ("manifest.json", "comparison.json", "bridge-manifest.json"):
            assert not (run / forbidden).exists(), forbidden
        envelope = fb.read_envelope(inst.report_dir, case_id)
        assert envelope["schema_version"] == "stage3-runner-observation.v1"
        assert envelope["runner"] == "contract-blackbox" and envelope["case_id"] == case_id
        assert envelope["run_index"] == 1
        rows = envelope["source_files"]
        # N1a：第 6 個來源檔 instance-roots.json（design-newwork §7.4；N1a-1、N1a-10）。
        # D-PR3：第 7 個來源檔 daemon-identity.ndjson（Stage 3 機制設計 r4 ID-4）。
        assert sorted(row["path"] for row in rows) == sorted(
            (*SOURCE_FILES, "source/instance-roots.json", fb.DAEMON_IDENTITY_REL))
        for row in rows:
            assert row["sha256"] == _sha256((run / row["path"]).read_bytes()), row["path"]
        # 原始報告位元組保持原樣（adapter 不改寫 pytest 子行程寫的檔）。
        written = ctx.bb.written[("B", 1, case_id)]
        assert (run / "source" / "l1-results.json").read_bytes() == written["l1"]
        assert (run / "source" / "junit.xml").read_bytes() == written["junit"]
        assert (run / "source" / "cli-observations.ndjson").read_bytes() == written["cli"]
        assert (run / "source" / "instance-roots.json").read_bytes() == written["roots"]
        assert written["daemon_identity"] and (run / fb.DAEMON_IDENTITY_REL).read_bytes() == written["daemon_identity"]
        # adapter 以 SW_STAGE3_INSTANCE_ROOTS 指向本 run 的 roots 檔（絕對路徑），並以 --basetemp 指定 basetemp 根。
        call = ctx.calls_for(case_id)[0]
        env_path = Path(call["env"][fb.INSTANCE_ROOTS_ENV])
        assert env_path.is_absolute() and env_path.resolve() == (run / "source" / "instance-roots.json").resolve()
        basetemp = fb.basetemp_of(call["argv"])
        assert basetemp and Path(basetemp).is_absolute()
        assert _json(run / "source" / "instance-roots.json") == {
            "schema_version": "stage3-instance-roots.v1", "roots": [{"label": "basetemp", "path": basetemp}],
        }


# ---------------------------------------------------------------- 6. release manifest 複本


def test_blackbox_release_manifest_copy_matches_frozen(make_ctx):
    ctx = make_ctx()
    for label in ("A", "B"):
        inst, _ = _pass(ctx, label)
        side = ctx.side(label)
        frozen = (Path(ctx.m.repo_root) / side.release_manifest.path).read_bytes()
        copy = (fb.run_dir(inst.report_dir, BB) / "source" / "release-manifest.json").read_bytes()
        assert copy == frozen and _sha256(copy) == side.release_manifest.sha256
        envelope = fb.read_envelope(inst.report_dir, BB)
        assert envelope["artifacts"]["release_manifest_sha256"] == side.release_manifest.sha256

    # 凍結之後 bundle 內的 release manifest 被改動：SHA 不等於凍結值 → INFRA，且 envelope 不寫 artifacts。
    path = Path(ctx.m.repo_root) / ctx.side("B").release_manifest.path
    path.write_bytes(path.read_bytes() + b"\n")
    inst, result = ctx.run("B", round=2)
    assert result.status == "INFRA_ERROR", result.notes
    assert not _has_note(result, "unsupported runner")
    envelope_path = fb.run_dir(inst.report_dir, BB) / "runner-observation.json"
    if envelope_path.exists():
        assert not _json(envelope_path).get("artifacts")


# ---------------------------------------------------------------- 7. run context 傳入並核對


def test_blackbox_run_context_passed_and_verified(make_ctx):
    ctx = make_ctx()
    inst, result = _pass(ctx)
    call = ctx.runner.pytest_calls()[0]
    context_file = Path(call["env"][fb.CONTEXT_ENV])
    assert _sha256(context_file.read_bytes()) == ctx.m.candidate_context.sha256
    assert ctx.verify("B", result) == []
    raw = _json(fb.run_dir(inst.report_dir, BB) / "source" / "l1-results.json")
    assert raw["stage3_context"] == {"sha256": ctx.m.candidate_context.sha256,
                                     "context": dict(ctx.m.candidate_context_doc)}

    doc = dict(ctx.m.candidate_context_doc)
    cases = [
        (None, "run context missing"),
        ({"sha256": "0" * 64, "context": doc}, "run context mismatch"),
        ({"sha256": ctx.m.candidate_context.sha256, "context": {**doc, "run_id": "other-run-id"}},
         "run context mismatch"),
    ]
    for round_, (value, expected) in enumerate(cases, start=2):
        ctx.bb.set(BB, side="B", round=round_, stage3_context=value)
        _, mismatched = ctx.run("B", round=round_)
        assert expected in ctx.verify("B", mismatched), (value, mismatched.identity)

    no_context = dataclasses.replace(ctx.m, candidate_context=None, candidate_context_doc=None,
                                     candidate_context_loaded_sha256=None)
    calls_before = len(ctx.runner.pytest_calls())
    inst, unavailable = ctx.run("A", m=no_context)
    assert unavailable.status == "INFRA_ERROR"
    assert _has_note(unavailable, "run context unavailable")
    assert len(ctx.runner.pytest_calls()) == calls_before
    assert (inst.report_dir / "endpoints.json").is_file()


# ---------------------------------------------------------------- 8. identity 列取自量測

def _patch_start_cli_sha(value: dict[str, Any]) -> None:
    value["start"]["cli_sha256"] = "f" * 64


def _patch_start_error(value: dict[str, Any]) -> None:
    value["start"]["error"] = "unresolved"


def _patch_end_none(value: dict[str, Any]) -> None:
    value["end"] = None


def test_blackbox_identity_rows_measured(make_ctx):
    ctx = make_ctx(case_ids=(BB, BB2))
    for label in ("A", "B"):
        inst, result = _pass(ctx, label)
        rows = result.identity["runs"]
        assert sorted(row["case_id"] for row in rows) == sorted(ctx.m.case_ids)
        for row in rows:
            assert row["runner"] == "contract-blackbox"
            raw = _json(fb.run_dir(inst.report_dir, row["case_id"]) / "source" / "l1-results.json")
            start = raw["deployed_content"]["start"]
            assert row["deployed_content"] == raw["deployed_content"]
            assert row["stage3_context"] == raw["stage3_context"]
            assert row["artifacts"]["cli"]["sha256"] == start["cli_sha256"]
            assert row["artifacts"]["daemon"]["sha256"] == start["daemon_sha256"]
            assert row["artifacts"]["release_manifest_sha256"] == start["release_manifest_sha256"]
        assert ctx.verify(label, result) == []

    # 取自量測、不是抄 release manifest：報告量到的 CLI SHA 不同，T5B 視圖就跟著不同。
    ctx.bb.set(BB, side="B", round=2, deployed_patch=_patch_start_cli_sha)
    _, measured = ctx.run("B", round=2)
    assert "cli sha256 mismatch" in ctx.verify("B", measured)

    # 旁載檔：量到的樹不等於凍結樹。
    install = fs.sideloaded_install(ctx.side("B"), ctx.tmp / "versions" / "v")
    ctx.bb.set(BB, side="B", round=3, deployed=install)
    _, sideloaded = ctx.run("B", round=3)
    assert "deployed tree mismatch" in ctx.verify("B", sideloaded)


@pytest.mark.parametrize(
    "behavior",
    [{"deployed": None}, {"deployed_patch": _patch_start_error}, {"deployed_patch": _patch_end_none}],
    ids=["null", "start-error", "end-none"],
)
def test_blackbox_identity_unmeasured_content(make_ctx, behavior):
    ctx = make_ctx()
    _pass(ctx, "A")
    ctx.bb.set(BB, side="B", **behavior)
    _, result = ctx.run("B")
    assert not _has_note(result, "unsupported runner")
    assert "deployed content unmeasured" in ctx.verify("B", result)


# ---------------------------------------------------------------- 9. 不支援的平台 fail closed


def test_blackbox_unsupported_platform_fails_closed(make_ctx):
    ctx = make_ctx()
    _pass(ctx, "A")
    calls_before = len(ctx.runner.pytest_calls())
    windows = dataclasses.replace(ctx.m, platform="windows")
    inst, result = ctx.run("B", m=windows)
    assert result.status == "INFRA_ERROR"
    assert len(ctx.runner.pytest_calls()) == calls_before, "不支援的平台不得啟動任何 pytest"
    assert not _has_note(result, "unsupported runner")
    assert any("unsupported" in str(note) and "platform" in str(note) and "windows" in str(note)
               for note in result.notes), result.notes
    assert (inst.report_dir / "endpoints.json").is_file()


# ---------------------------------------------------------------- 10. extra_args 政策（U6）


@pytest.mark.parametrize("token", ["--verbose", "-v"])
def test_blackbox_extra_args_allowed_tokens_are_not_forwarded(make_ctx, token):
    ctx = make_ctx()
    _, result = _pass(ctx, m=_with_suite(ctx.m, extra_args=(token,)))
    for call in ctx.runner.pytest_calls():
        assert token not in call["argv"][3:], "extra_args 是 func-test 的參數，不得轉給 pytest"
    assert result.rc == 0


@pytest.mark.parametrize("token", ["--maxfail=1", "-x", "--collect-only", "-k"])
def test_blackbox_extra_args_policy(make_ctx, token):
    ctx = make_ctx()
    _pass(ctx, "A")
    calls_before = len(ctx.runner.pytest_calls())
    inst, result = ctx.run("B", m=_with_suite(ctx.m, extra_args=(token,)))
    assert result.status == "INFRA_ERROR"
    assert not _has_note(result, "unsupported runner")
    assert len(ctx.runner.pytest_calls()) == calls_before, "非法 token 必須在任何呼叫前使整側 INFRA"
    assert (inst.report_dir / "endpoints.json").is_file()


# ---------------------------------------------------------------- 11. 與 bridge 共用期限


def test_blackbox_deadline_shared_with_bridge(make_ctx):
    # (a) bridge 用光期限：contract-blackbox 各案都不啟動，各記 case not run after suite timeout。
    ctx = make_ctx(case_ids=(PLAIN, BB, BB2))
    clock = Clock()
    ctx.bb.clock = clock
    ctx.runner.on("functest:", lambda argv, env: clock.advance(11.0))
    _, result = ctx.run("B", m=_with_suite(ctx.m, timeout_s=10.0), clock=clock)
    assert result.status == "INFRA_ERROR"
    assert ctx.runner.pytest_calls() == []
    assert _has_note(result, "suite timeout")
    for case_id in (BB, BB2):
        assert _note_for(result, case_id, "case not run after suite timeout"), (case_id, result.notes)

    # (b) bridge 用掉 3 秒；第一個 contract-blackbox 案把期限用光：不啟動下一案，PASS 轉 INFRA。
    ctx = make_ctx(case_ids=(PLAIN, BB, BB2))
    clock = Clock()
    ctx.bb.clock = clock
    ctx.runner.on("functest:", lambda argv, env: clock.advance(3.0))
    ctx.bb.set(BB, clock_advance=8.0)
    _, result = ctx.run("B", m=_with_suite(ctx.m, timeout_s=10.0), clock=clock)
    calls = ctx.runner.pytest_calls()
    assert [fb.pytest_nodeids(call["argv"]) for call in calls] == [[fb.source_ref_of(BB, ctx.m.repo_root)]]
    assert calls[0]["timeout"] == 7.0, "共用 deadline：bridge 已用 3 秒，contract-blackbox 只剩 7 秒"
    assert result.status == "INFRA_ERROR"
    assert _note_for(result, BB2, "suite timeout"), result.notes

    # (c) 已核對的 FAIL 不被期限逾時降級。
    ctx = make_ctx(case_ids=(PLAIN, BB, BB2))
    clock = Clock()
    ctx.bb.clock = clock
    ctx.runner.on("functest:", lambda argv, env: clock.advance(3.0))
    ctx.bb.set(BB, clock_advance=8.0, outcomes=("failed",))
    _, result = ctx.run("B", m=_with_suite(ctx.m, timeout_s=10.0), clock=clock)
    assert result.status == "FAIL", result.notes
    assert _note_for(result, BB2, "suite timeout"), result.notes


@pytest.mark.parametrize("verdict, expected", [("passed", "INFRA_ERROR"), ("failed", "FAIL")])
def test_blackbox_deadline_checked_after_last_case(make_ctx, verdict, expected):
    ctx = make_ctx()
    clock = Clock()
    ctx.bb.clock = clock
    ctx.bb.set(BB, clock_advance=11.0, outcomes=(verdict,))
    _, result = ctx.run("B", m=_with_suite(ctx.m, timeout_s=10.0), clock=clock)
    assert result.status == expected, result.notes
    assert not _has_note(result, "unsupported runner")
    assert _has_note(result, "suite timeout")


# ---------------------------------------------------------------- 12. 例外收斂與中斷往外拋

# 哨兵：路徑片段＋憑證片段各一。路徑改用虛構根目錄（R-21 會把 `/home/<名稱>/…` 判為本機路徑）；
# 例外訊息若外洩，路徑特徵（sentinel_root／secret-user）與憑證特徵（hunter2）都能被抓到。
_SECRET_PATH = "/sentinel_root/secret-user/key.pem"
_SECRET_CRED = "password=hunter2"
_SECRET = f"{_SECRET_PATH} {_SECRET_CRED}"
_SECRET_MARKERS = ("sentinel_root", "secret-user", "hunter2")


def _tree_bytes(root: Path) -> bytes:
    return b"".join(path.read_bytes() for path in sorted(root.rglob("*")) if path.is_file())


@pytest.mark.parametrize("first, expected", [(("failed",), "FAIL"), (("passed",), "INFRA_ERROR")],
                         ids=["verified-fail-kept", "pass-becomes-infra"])
def test_blackbox_exception_converges_and_interrupt_propagates(make_ctx, first, expected):
    ctx = make_ctx(case_ids=(BB, BB2, BB3))
    first_case, second_case, third_case = ctx.m.case_ids
    ctx.bb.set(first_case, outcomes=first)
    ctx.bb.raise_on(second_case, RuntimeError(_SECRET))
    inst, result = ctx.run("B")
    assert result.status == expected, result.notes
    assert not _has_note(result, "unsupported runner")
    assert _has_note(result, "RuntimeError"), "notes 只記例外型別與階段"
    assert not any(marker in str(note) for marker in _SECRET_MARKERS for note in result.notes)
    leaked = _tree_bytes(inst.root)
    assert not any(marker.encode() in leaked for marker in _SECRET_MARKERS), "寫出的任何檔都不得含例外訊息"
    assert _note_for(result, third_case, "not run"), "例外後停止後續案例，並各自留下 note"
    assert len(ctx.runner.pytest_calls()) == 2
    assert fb.run_dir(inst.report_dir, first_case, 1).is_dir()
    assert (inst.report_dir / "endpoints.json").is_file()


@pytest.mark.parametrize("interrupt", [KeyboardInterrupt, SystemExit], ids=["keyboard-interrupt", "system-exit"])
def test_blackbox_interrupt_propagates_and_keeps_evidence(make_ctx, interrupt):
    ctx = make_ctx(case_ids=(BB, BB2))
    first_case, second_case = ctx.m.case_ids
    ctx.bb.raise_on(second_case, interrupt(), side="B")
    _pass(ctx, "A")      # 正向基準（A 側不受 B 側例外影響；先確認 adapter 已接上）
    with pytest.raises(interrupt):
        ctx.run("B")
    inst = ctx.inst("B")
    assert (fb.run_dir(inst.report_dir, first_case) / "runner-observation.json").is_file()
    assert (inst.report_dir / "endpoints.json").is_file()


# ---------------------------------------------------------------- 13. 多 runner 合併

_BRIDGE = {
    "pass": {},
    "fail": {"verdict": "FAIL", "rc": 1},
    "infra": {"verdict": "SKIP"},
}
_BLACKBOX = {
    "pass": {},
    "fail": {"outcomes": ("failed",)},
    "infra": {"outcomes": ("skipped",)},
}


@pytest.mark.parametrize(
    "bridge, blackbox, expected",
    [
        ("pass", "pass", "PASS"),
        ("fail", "pass", "FAIL"),
        ("pass", "fail", "FAIL"),
        ("infra", "fail", "FAIL"),
        ("fail", "infra", "FAIL"),
        ("pass", "infra", "INFRA_ERROR"),
        ("infra", "pass", "INFRA_ERROR"),
    ],
)
def test_run_side_merges_bridge_and_blackbox(make_ctx, bridge, blackbox, expected):
    ctx = make_ctx(case_ids=(PLAIN, BB))
    ctx.ft.set(PLAIN, **_BRIDGE[bridge])
    ctx.bb.set(BB, **_BLACKBOX[blackbox])
    inst, result = ctx.run("B")
    assert result.status == expected, result.notes
    assert not _has_note(result, "unsupported runner")
    assert [call["kind"] for call in ctx.runner.calls if call["kind"] in {"functest", "pytest"}] == [
        "functest", "pytest"], "順序固定 bridge → contract-blackbox"
    # identity 的 runs 為兩種 runner 的聯集（被跳過、沒有 run 目錄的案例不在其中）。
    identity_ids = {row["case_id"] for row in result.identity["runs"]}
    assert {case for case, kind in ((PLAIN, bridge), (BB, blackbox)) if kind != "infra"} <= identity_ids
    assert identity_ids <= {PLAIN, BB}
    if blackbox != "infra":
        assert {row["case_id"]: row.get("runner") for row in result.identity["runs"]}[BB] == "contract-blackbox"
    if expected == "PASS":
        assert ctx.verify("B", result) == []
        assert result.rc == 0


@pytest.mark.parametrize(
    "bridge_rc, blackbox_rc, expected",
    [(0, 0, 0), (1, 0, 1), (0, 1, 1), (1, 2, 2), (3, 1, 3)],
)
def test_run_side_merges_bridge_and_blackbox_rc(make_ctx, bridge_rc, blackbox_rc, expected):
    ctx = make_ctx(case_ids=(PLAIN, BB))
    ctx.ft.set(PLAIN, rc=bridge_rc, verdict="PASS" if bridge_rc == 0 else "FAIL")
    ctx.bb.set(BB, rc=blackbox_rc, exit_code=blackbox_rc,
               outcomes=("passed",) if blackbox_rc == 0 else ("failed",))
    _, result = ctx.run("B")
    assert not _has_note(result, "unsupported runner")
    assert result.rc == expected, result.notes


def test_run_side_scans_leaked_daemon_after_each_adapter(make_ctx):
    ctx = make_ctx(case_ids=(PLAIN, BB))
    probe = fs.RecordingProbe()
    _, result = _pass(ctx, probe=probe)
    assert len(probe.scan_not_before) == 2, "各 adapter 各掃一次"

    solo = make_ctx(case_ids=(BB,))
    probe = fs.RecordingProbe()
    _pass(solo, probe=probe)
    assert len(probe.scan_not_before) == 1

    # bridge 之後乾淨、contract-blackbox 之後才出現殘留 daemon：INFRA，證明 contract-blackbox 之後也掃了。
    late = make_ctx(case_ids=(PLAIN, BB))
    daemon = str(late.side("B").daemon_exe)
    probe = fs.RecordingProbe(by_exe={daemon: [(), (777,)]})
    _, result = late.run("B", probe=probe)
    assert result.status == "INFRA_ERROR"
    assert _has_note(result, "leaked daemon")
    assert not _has_note(result, "unsupported runner")


def test_blackbox_runs_alongside_unsupported_runner(make_ctx):
    """design-5b2 §3.3：不支援的 runner 只擋它自己，contract-blackbox 案仍照跑（原列斷言改放此處）。"""
    native = fs.cases_with_suite(REPO_ROOT, "windows-native", within=fb.lock_case_ids(fb.WINDOWS_EXIT, "windows"))[0]
    ctx = make_ctx(case_ids=(PLAIN, BB, native))
    inst, result = ctx.run("A")
    assert result.status == "INFRA_ERROR"
    assert _has_note(result, "unsupported runner: windows-native")
    assert not _has_note(result, "unsupported runner: contract-blackbox")
    assert len(ctx.runner.functest_calls()) == 1
    assert len(ctx.calls_for(BB)) == 1, "contract-blackbox 案此時會被執行"
    assert (fb.run_dir(inst.report_dir, BB) / "runner-observation.json").is_file()
    assert (inst.report_dir / "endpoints.json").is_file()


# ---------------------------------------------------------------- 13b. invariant 證據、零 CLI 案、參數化折疊（第三批）

INVARIANT_REL = "source/invariant-evidence.json"


def test_blackbox_invariant_evidence_written(make_ctx):
    """U4 已定：每案 ``invariants: []``；原始檔與 envelope 一致，``safety_violations`` 為空（SPEC-GAP）。

    contract-blackbox 不產生 invariant 證據：``safety_violations`` 恆為空不代表做過安全檢查，
    產品的 invariant 違反只會以測試本體失敗（``product_failures``）呈現。
    """
    cases = (BB, BB2)
    ctx = make_ctx(case_ids=cases)
    ctx.bb.set(BB2, side="B", outcomes=("failed",))        # B 側失敗的案例也不得產生 invariant 證據
    a_dir, b_dir = _run_ab(ctx)
    for report_dir in (a_dir, b_dir):
        for case_id in cases:
            run = fb.run_dir(report_dir, case_id)
            raw = (run / INVARIANT_REL).read_bytes()
            assert json.loads(raw.decode("utf-8")) == {"schema_version": "stage3-invariant-evidence.v1", "invariants": []}
            envelope = fb.read_envelope(report_dir, case_id)
            assert envelope["invariants"] == []
            hashes = {row["path"]: row["sha256"] for row in envelope["source_files"]}
            assert hashes[INVARIANT_REL] == _sha256(raw)
    result = _diff(a_dir, b_dir, set(cases))
    assert result["safety_violations"] == []
    assert [item["case"] for item in result["product_failures"]] == [BB2]
    assert not any("invariant" in problem for problem in _problems(result, "a") + _problems(result, "b"))


def test_blackbox_zero_cli_case_writes_empty_observation_file(make_ctx):
    """零 CLI 呼叫的案：寫出 0 位元組觀測檔並列入 ``source_files``；verdict 依 l1 結果；adapter 不另判 INFRA。

    不得 PASS 的保證改由 T7B 負責：交給 ``diff_l15`` 時，未列名的案得到 ``missing required observation: cli_observations[0]``。
    """
    ctx = make_ctx(case_ids=(BB, BB2))
    ctx.bb.set(BB, calls=())                                   # 零呼叫（l1 全 passed）
    ctx.bb.set(BB2, side="A", calls=())                        # 零呼叫（l1 全 passed）
    ctx.bb.set(BB2, side="B", calls=(), outcomes=("failed",))  # 零呼叫且 l1 failed
    a_inst, a_result = ctx.run("A")
    b_inst, b_result = ctx.run("B")
    assert (a_result.status, b_result.status) == ("PASS", "FAIL"), (a_result.notes, b_result.notes)
    for result in (a_result, b_result):
        assert not _has_note(result, "unsupported runner")
        assert not _has_note(result, "no product cli observation"), "adapter 不判斷零觀測（U2 已定）"

    expected = {"A": {BB: "PASS", BB2: "PASS"}, "B": {BB: "PASS", BB2: "FAIL"}}
    for label, inst in (("A", a_inst), ("B", b_inst)):
        for case_id in (BB, BB2):
            run = fb.run_dir(inst.report_dir, case_id)
            log = run / "source" / "cli-observations.ndjson"
            assert log.is_file() and log.read_bytes() == b"", f"{label}/{case_id} 必須有 0 位元組觀測檔"
            envelope = fb.read_envelope(inst.report_dir, case_id)
            assert envelope["verdict"] == expected[label][case_id], "envelope verdict 依 l1 結果決定，不因零觀測改判"
            assert envelope["cli_observations"] == []
            hashes = {row["path"]: row["sha256"] for row in envelope["source_files"]}
            assert hashes["source/cli-observations.ndjson"] == _sha256(b"")

    # 零觀測不被 adapter 判 INFRA（上面 A 側 PASS）；T7B 才負責擋下。
    result = _diff(a_inst.report_dir, b_inst.report_dir, {BB, BB2})
    assert result["ok"] is False
    for side in ("a", "b"):
        assert result["integrity"][side] is False
        assert any("missing required observation: cli_observations[0]" in problem for problem in _problems(result, side))


@pytest.mark.parametrize(
    "outcomes, expected, note",
    [
        (("passed", "passed", "passed"), "PASS", None),
        (("passed", "failed", "passed"), "FAIL", None),
        (("passed", "skipped", "passed"), "INFRA_ERROR", "required case skipped: {case}"),
    ],
    ids=["all-passed", "one-failed", "one-skipped"],
)
def test_blackbox_parametrized_case_folded_verdict(make_ctx, outcomes, expected, note):
    """參數化案例折疊（§7.3）：以基底 nodeid 跑一個 session；任一變體 failed → FAIL；skipped → INFRA；全 passed → PASS。

    ``case_results`` 逐變體列出 nodeid（分母以案為單位，變體不另算一案）。
    """
    ctx = make_ctx(case_ids=(MATRIX,))
    ctx.bb.set(MATRIX, outcomes=outcomes)
    inst, result = ctx.run("B")
    assert result.status == expected, result.notes
    assert not _has_note(result, "unsupported runner")
    if note is not None:
        assert _has_note(result, note.format(case=MATRIX))
    assert len(ctx.calls_for(MATRIX)) == 1, "全部變體只在一個 pytest session 內執行"

    base = fb.source_ref_of(MATRIX, ctx.m.repo_root)
    nodeids = [f"{base}[{variant}]" for variant in fb.DEFAULT_VARIANTS[MATRIX]]
    assert len(nodeids) == 3
    if expected in {"PASS", "FAIL"}:
        envelope = fb.read_envelope(inst.report_dir, MATRIX)
        assert envelope["verdict"] == expected
        assert [row["nodeid"] for row in envelope["case_results"]] == nodeids
        assert result.rc == (0 if expected == "PASS" else 1)
        assert set(load_case_runs(inst.report_dir)) == {MATRIX}, "一案一份 run（不因變體增加案）"
        raw = _json(fb.run_dir(inst.report_dir, MATRIX) / "source" / "l1-results.json")
        assert raw["collected"] == nodeids


# ---------------------------------------------------------------- 14. endpoints.json 的 ephemeral 來源


def test_blackbox_endpoints_ephemeral_from_cli_observations(make_ctx):
    ctx = make_ctx()
    cli = str(ctx.side("B").cli_exe)
    good_socket = "/tmp/sw-bb-ep1/run/serialwrapd.sock"
    good_endpoint = "/tmp/sw-bb-ep2/run/serialwrapd.sock"
    good_tcp = "tcp://127.0.0.1:48700"
    ctx.bb.set(BB, calls=(
        {"args": ("daemon", "status"), "socket": good_socket},
        {"argv": [cli, f"--endpoint={good_endpoint}", "session", "list"]},
        {"argv": [cli, "--endpoint", good_tcp, "daemon", "status"]},
        {"args": ("daemon", "status"), "socket": "run/serialwrapd.sock"},            # 相對路徑：不收
        {"args": ("daemon", "status"), "socket": "~/sw/run/serialwrapd.sock"},       # 含 ~：不收
        {"args": ("daemon", "status"), "socket": "/tmp/{run}/run/serialwrapd.sock"},  # 含大括號：不收
        {"args": ("daemon", "status"), "socket": good_socket},                        # 重複：只收一次
        {"args": ("daemon", "status"), "socket": None},                               # 沒有 --socket：不收
    ))
    inst, result = _pass(ctx)
    document = _endpoints(inst)
    assert document["endpoints"] == [] and document["device_paths"] == [] and document["lock_paths"] == []
    assert document["ephemeral"]["device_paths"] == [] and document["ephemeral"]["lock_paths"] == []
    assert sorted(document["ephemeral"]["endpoints"]) == sorted([good_socket, good_endpoint, good_tcp])
    assert len(document["ephemeral"]["endpoints"]) == 3


# ---------------------------------------------------------------- plan 1937：T7B 觀測資料契約（contract-blackbox 版）


def _run_ab(ctx: Ctx, **kwargs: Any) -> tuple[Path, Path]:
    a_inst, _ = ctx.run("A", **kwargs)
    b_inst, _ = ctx.run("B", **kwargs)
    return a_inst.report_dir, b_inst.report_dir


def test_adapter_reports_follow_t7b_observation_contract_blackbox(make_ctx):
    cases = (BB, BB2)
    required = set(cases)

    # (1) 兩側觀測完全相同：ok，兩側完整性皆為真；不得只比兩份手寫 fixture。
    same = make_ctx(case_ids=cases)
    a_dir, b_dir = _run_ab(same)
    result = _diff(a_dir, b_dir, required)
    assert result["ok"] is True, result["integrity_problems"]
    assert result["integrity"]["a"] is True and result["integrity"]["b"] is True
    assert set(load_case_runs(b_dir)) == required

    # (2) B 側逐案 FAIL：product_failures 只有該案，source_ref 定位 source/l1-results.json#results[i]。
    failing = make_ctx(case_ids=cases)
    failing.bb.set(BB, side="B", outcomes=("failed",))
    a_dir, b_dir = _run_ab(failing)
    result = _diff(a_dir, b_dir, required)
    assert [item["case"] for item in result["product_failures"]] == [BB]
    source_ref = result["product_failures"][0]["source_ref"]
    path, _, marker = source_ref.partition("#")
    assert path == f"{BB}/contract-blackbox/1/source/l1-results.json" and marker == "results[0]"
    raw = _json(b_dir / path)
    assert raw["results"][0]["outcome"] == "failed"

    # (3) 宣告根（N1a，design-newwork §7.4）：兩側各自的 basetemp 不同，觀測內容含各自的暫存路徑；
    # adapter 實際產生的 roots 檔經 T7B 讀取後替換成 <ROOT:basetemp>，完整相同的觀測仍可比較。
    declared = make_ctx(case_ids=cases)
    declared.bb.set(BB, calls=({
        "args": ("event", "reload", "--config=<<BASETEMP>>/cfg.yaml"), "socket": None,
        "stdout": json.dumps({"ok": True, "state_path": "<<BASETEMP>>/state.json"}),
    },))
    a_dir, b_dir = _run_ab(declared)
    roots = {}
    for side, report_dir in (("A", a_dir), ("B", b_dir)):
        call = next(call for call in declared.calls_for(BB) if call["env"]["SW_STAGE3_SIDE"] == side)
        basetemp = fb.basetemp_of(call["argv"])
        assert basetemp and Path(basetemp).is_absolute(), (side, call["argv"])
        run = fb.run_dir(report_dir, BB)
        assert _json(run / "source" / "instance-roots.json")["roots"] == [{"label": "basetemp", "path": basetemp}]
        # 觀測檔是 NDJSON，stdout 又是一層 JSON；Windows 路徑的反斜線在原文中會被跳脫，
        # 所以解析後再比對 argv token 與 stdout 內的字串值，不對原文做子字串比對。
        observations = [
            json.loads(line)
            for line in (run / "source" / "cli-observations.ndjson").read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]
        argv_tokens = [token for obs in observations for token in obs.get("argv", ())]
        stdout_values = [
            value
            for obs in observations
            if isinstance(obs.get("stdout"), str) and obs["stdout"].lstrip().startswith("{")
            for value in json.loads(obs["stdout"]).values()
        ]
        assert f"--config={basetemp}/cfg.yaml" in argv_tokens, (side, argv_tokens)
        assert f"{basetemp}/state.json" in stdout_values, (side, stdout_values)
        roots[side] = basetemp
    assert roots["A"] != roots["B"], "兩側 run 必須各自有暫存根，否則這個情境沒有意義"
    result = _diff(a_dir, b_dir, required)
    assert result["differences"] == []
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["ok"] is True

    # (4) NA（a_side，design-newwork §4.3「adapter（A 側）不執行，寫 NA 紀錄；B 側照常執行」、§7.4 N3 列）：
    # adapter 實際寫出的兩側目錄交給 T7B：A 側 NA 被接受、不進 a_cases；B 側照常執行並進 b_cases。
    listed = make_ctx(case_ids=(BB, A_SIDE))
    a_dir, b_dir = _run_ab(listed)
    assert [call["side"] for call in listed.calls_for(A_SIDE)] == ["B"], "a_side 案只在 B 側執行一次"
    assert fb.read_envelope(a_dir, A_SIDE) == fb.not_applicable_record(A_SIDE, fd.NA_A)
    result = _diff(a_dir, b_dir, {BB, A_SIDE})
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["not_applicable"] == {"a": {A_SIDE: fd.NA_A}, "b": {}}
    assert A_SIDE not in result["a_cases"] and result["b_cases"][A_SIDE] == "PASS"
    assert result["differences"] == []
    assert result["ok"] is True

    # (5) NA（both_sides，U2 工具自測 #9）：兩側都不執行、都寫 NA 紀錄；兩側 cases 都沒有它。
    both = make_ctx(case_ids=(BB, BOTH))
    a_dir, b_dir = _run_ab(both)
    assert both.calls_for(BOTH) == [], "both_sides 案兩側都零次 pytest 呼叫"
    for report_dir in (a_dir, b_dir):
        assert fb.read_envelope(report_dir, BOTH) == fb.not_applicable_record(BOTH, fd.NA_BOTH)
    result = _diff(a_dir, b_dir, {BB, BOTH})
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["not_applicable"] == {"a": {BOTH: fd.NA_BOTH}, "b": {BOTH: fd.NA_BOTH}}
    assert BOTH not in result["a_cases"] and BOTH not in result["b_cases"]
    assert result["ok"] is True

    # (6) verdict-only（§4.3「照常執行，寫 0 位元組觀測檔」）：兩側都執行；零觀測不被 adapter 判 INFRA，
    # T7B 依清單只比 verdict（V-1、V-5）。
    verdict_only = make_ctx(case_ids=(BB, VO))
    verdict_only.bb.set(VO, calls=())                     # 清單案在真實 pytest 中不產生任何 CLI 觀測
    a_dir, b_dir = _run_ab(verdict_only)
    assert [call["side"] for call in verdict_only.calls_for(VO)] == ["A", "B"], "verdict-only 案兩側照常執行"
    for report_dir in (a_dir, b_dir):
        assert (fb.run_dir(report_dir, VO) / "source" / "cli-observations.ndjson").read_bytes() == b""
        envelope = fb.read_envelope(report_dir, VO)
        assert envelope["verdict"] == "PASS" and envelope["cli_observations"] == []
    result = _diff(a_dir, b_dir, {BB, VO})
    assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
    assert result["verdict_only_cases"] == [VO]
    assert result["a_cases"][VO] == "PASS" and result["b_cases"][VO] == "PASS"
    assert result["not_applicable"] == {"a": {}, "b": {}}
    assert result["ok"] is True


def test_fake_basetemp_fill_keeps_json_stdout_valid_for_windows_paths():
    # 上一個測試的宣告根情境在 hosted Windows 跑：basetemp 是含反斜線的磁碟機路徑。
    # 替身若把路徑原樣填進已序列化的 JSON stdout，stdout 就不是合法 JSON，觀測斷言與比較都會失真。
    win = r"C:\Users\runneradmin\AppData\Local\Temp\sw3bt-ab12"
    stdout = json.dumps({"ok": True, "state_path": "<<BASETEMP>>/state.json"})
    with pytest.raises(ValueError):
        json.loads(stdout.replace(fb.BASETEMP_TOKEN, win))   # 舊寫法：原文替換
    assert json.loads(fb.fill_basetemp_stdout(stdout, win)) == {"ok": True, "state_path": f"{win}/state.json"}
    posix = "/tmp/sw3bt-ab12"
    assert fb.fill_basetemp_stdout(stdout, posix) == stdout.replace(fb.BASETEMP_TOKEN, posix)
    assert fb.fill_basetemp_stdout(f"plain {fb.BASETEMP_TOKEN}/x", win) == f"plain {win}/x"
    assert fb.fill_basetemp_stdout(stdout.replace(fb.BASETEMP_TOKEN, "/fixed"), win) == stdout.replace(
        fb.BASETEMP_TOKEN, "/fixed")


@pytest.mark.parametrize("rel", SOURCE_FILES)
def test_adapter_reports_t7b_missing_source_file_breaks_integrity(make_ctx, rel):
    ctx = make_ctx(case_ids=(BB,))
    a_dir, b_dir = _run_ab(ctx)
    assert _diff(a_dir, b_dir, {BB})["integrity"]["b"] is True, "正向基準：未刪檔時 B 側完整"
    (fb.run_dir(b_dir, BB) / rel).unlink()
    result = _diff(a_dir, b_dir, {BB})
    assert result["integrity"]["b"] is False
    assert any(f"missing source file: {rel}" in problem for problem in _problems(result))


def test_adapter_reports_t7b_dropped_observation_row_breaks_integrity(make_ctx):
    ctx = make_ctx(case_ids=(BB,))
    ctx.bb.set(BB, calls=({"args": ("daemon", "status")}, {"args": ("session", "list")}))
    a_dir, b_dir = _run_ab(ctx)
    assert _diff(a_dir, b_dir, {BB})["integrity"]["b"] is True
    envelope_path = fb.run_dir(b_dir, BB) / "runner-observation.json"
    envelope = _json(envelope_path)
    assert len(envelope["cli_observations"]) == 2
    envelope["cli_observations"].pop()
    fakes_ab_diff.write_json(envelope_path, envelope)
    assert _diff(a_dir, b_dir, {BB})["integrity"]["b"] is False


@pytest.mark.parametrize("tamper", ["release-copy", "envelope-cli-sha", "cli-pair-differs"])
def test_adapter_reports_t7b_wrong_artifact_breaks_integrity(make_ctx, tamper):
    case_id = fb.OUTSIDE_SELECTOR[0]
    ctx = make_ctx(case_ids=(case_id,))
    a_dir, b_dir = _run_ab(ctx)
    assert _diff(a_dir, b_dir, {case_id})["integrity"]["b"] is True, "正向基準：未竄改時 B 側完整"
    run = fb.run_dir(b_dir, case_id)
    envelope_path = run / "runner-observation.json"
    envelope = _json(envelope_path)
    if tamper == "release-copy":
        # 原始 release manifest 複本被換掉：SHA 與 source_files／envelope 不符。
        (run / "source" / "release-manifest.json").write_bytes(b'{"schema_version":1}\n')
    elif tamper == "envelope-cli-sha":
        envelope["artifacts"]["cli"]["sha256"] = "0" * 64
        fakes_ab_diff.write_json(envelope_path, envelope)
    else:
        # B 側自洽地換成另一個 CLI（release manifest 複本、source_files、envelope 一併改），
        # 但 A/B 的 artifacts.cli.sha256 必須相等（契約 3）。
        release_path = run / "source" / "release-manifest.json"
        release = _json(release_path)
        release["components"]["cli"]["sha256"] = "1" * 64
        raw = fakes_ab_diff._json_bytes(release)
        release_path.write_bytes(raw)
        envelope["artifacts"]["cli"]["sha256"] = "1" * 64
        envelope["artifacts"]["release_manifest_sha256"] = _sha256(raw)
        for row in envelope["source_files"]:
            if row["path"] == "source/release-manifest.json":
                row["sha256"] = _sha256(raw)
        fakes_ab_diff.write_json(envelope_path, envelope)
    result = _diff(a_dir, b_dir, {case_id})
    assert result["integrity"]["b"] is False, result["integrity_problems"]
    if tamper == "cli-pair-differs":
        assert any("artifact identity mismatch: artifacts.cli.sha256" in problem for problem in _problems(result))


# ---------------------------------------------------------------- plan 1938：Linux 各 runner 合併後等於分母


def test_all_runner_reports_match_frozen_required_set(make_ctx):
    required = fb.lock_case_ids(fb.LINUX_EXIT, "linux")
    assert len(required) > 0
    ctx = make_ctx(case_ids=None)
    assert set(ctx.m.case_ids) == set(required), "T1 分母鎖是唯一的分母來源"
    rows = fs.case_rows(ctx.m.repo_root)
    runner_of = {case_id: _suites().RUNNER_BY_SUITE[rows[case_id]["suite"]] for case_id in required}
    assert set(runner_of.values()) == {"bridge", "contract-blackbox"}

    disposition = importlib.import_module("tools.stage3.disposition")
    dirs = {}
    for label in ("A", "B"):
        inst, result = ctx.run(label)
        assert result.status == "PASS", result.notes
        assert ctx.verify(label, result) == []
        dirs[label] = inst.report_dir
        # D-PR1（DP-10、EL-6）：本段（EL-1）不交給引擎的案寫 NA 紀錄；登記在其他地點的（列, 側）本段沒有 run 目錄。
        # 現行處置表中後者兩側都有 s24-sup-systemd-runtime（EL-3）、
        # p7-latency-noise-control-latency-under-flood-with-events（EL-4）與 s24-upd-guards（EL-2，VERDICT_ONLY）；
        # B 側另有 EL-2 的 s24-upd-rollback-cross-stage（NA_A，A 側的 NA 紀錄在本段）。
        side_key = "a" if ctx.side(label).role == "baseline" else "b"
        plan = disposition.execution_plan(_repo_disposition(), fb.LINUX_EXIT, "linux", side_key, "EL-1")
        elsewhere = set(plan.not_in_segment) & set(required)
        expected_elsewhere = {"s24-sup-systemd-runtime", "p7-latency-noise-control-latency-under-flood-with-events",
                              "s24-upd-guards"}
        if side_key == "b":
            expected_elsewhere |= {fd.ROLLBACK_CASE}
        assert elsewhere == expected_elsewhere, (label, elsewhere)
        present = set(required) - elsewhere
        assert set(load_case_runs(inst.report_dir)) == present
        for case_id in present:
            runners = {path.name for path in (inst.report_dir / case_id).iterdir() if path.is_dir()}
            assert runners == {runner_of[case_id]}, (label, case_id, runners)
        na = (set(plan.na_rows) | elsewhere) & set(required)
        assert {row["case_id"] for row in result.identity["runs"]} == set(required) - na
    result = _diff(dirs["A"], dirs["B"], set(required))
    assert result["ok"] is True, result["integrity_problems"]
    assert result["integrity"]["a"] is True and result["integrity"]["b"] is True

    # 反例 1：少一個案例 → missing required case。
    victim = [case_id for case_id in required if runner_of[case_id] == "contract-blackbox"][-1]
    assert victim != "bc02-deferred-context-switch-clear"
    shutil.rmtree(dirs["B"] / victim)
    broken = _diff(dirs["A"], dirs["B"], set(required))
    assert broken["ok"] is False
    assert any(f"missing required case: {victim}" in problem for problem in _problems(broken, "b"))

    # 反例 2：錯 artifact（契約 5 點名的 bc02-deferred-context-switch-clear）。
    wrong = "bc02-deferred-context-switch-clear"
    envelope_path = fb.run_dir(dirs["B"], wrong) / "runner-observation.json"
    envelope = _json(envelope_path)
    envelope["artifacts"]["cli"]["sha256"] = "0" * 64
    fakes_ab_diff.write_json(envelope_path, envelope)
    assert _diff(dirs["A"], dirs["B"], set(required) - {victim})["integrity"]["b"] is False


def test_all_runner_reports_unsupported_runner_is_infra(make_ctx):
    """反例：Linux 出口之外的 runner（此處 windows-native）不得被靜默略過。"""
    native = fs.cases_with_suite(REPO_ROOT, "windows-native", within=fb.lock_case_ids(fb.WINDOWS_EXIT, "windows"))[0]
    ctx = make_ctx(case_ids=(PLAIN, BB, native))
    _, result = ctx.run("B")
    assert result.status == "INFRA_ERROR"
    assert _has_note(result, "unsupported runner: windows-native")
    assert not _has_note(result, "unsupported runner: contract-blackbox")
    assert len(ctx.calls_for(BB)) == 1


# ---------------------------------------------------------------- 15. 回傳文字不含例外字串（小 PR R1～R9 的 contract-blackbox 版）
#
# 規則與情況表在 tests/test_stage3_no_exception_text.py 的 docstring（R1～R9；本節為其「CB」列）。
# contract-blackbox adapter 的每個例外型 sink 只記受控標籤 ``safe_text.exception_label``：型別名稱，
# ``HarnessError`` 且 code 屬於原因碼登錄表者為 ``HarnessError(<code>)``；型別名稱不是 Python 識別字時
# 退回 ``Exception``（R2、R3）。case id、行程 comm 等自由文字走 ``token_label``／``name_label``（R5）。
# 例外型 sink 只收斂各自攔得到的型別，因此各 sink 帶「家族」：oserror／valueerror／any。

_CB_DETAIL = f"cannot open {_SECRET_PATH}\nPASSWORD=hunter2 密碼=パスワード ünï"
_CB_FORBIDDEN = ("sentinel_root", "secret-user", "hunter2", "PASSWORD", "密碼", "パスワード", "ünï")
_CB_WEIRD_NAME = "bad\n/sentinel_root/secret-user hunter2"


def _cb_weird(base: type[BaseException]) -> BaseException:
    """型別名稱含換行、路徑與憑證片段的例外：``type(exc).__name__`` 直接內插會整段外洩（R3）。"""
    return type(_CB_WEIRD_NAME, (base,), {})(_CB_DETAIL)


def _cb_payloads(family: str) -> list[Any]:
    from tools.stage3.reason_codes import HarnessError

    base = {
        "oserror": [
            pytest.param(OSError(f"[Errno 2] No such file or directory: '{_SECRET_PATH}'"), "OSError", id="os-path"),
            pytest.param(_cb_weird(OSError), "Exception", id="os-weird-type-name"),
        ],
        "valueerror": [
            pytest.param(ValueError(f"first line\n{_SECRET}"), "ValueError", id="value-multiline"),
            pytest.param(_cb_weird(ValueError), "Exception", id="value-weird-type-name"),
        ],
    }
    if family in base:
        return base[family]
    return [
        pytest.param(OSError(f"[Errno 2] No such file or directory: '{_SECRET_PATH}'"), "OSError", id="os-path"),
        pytest.param(ValueError(f"first line\n{_SECRET}"), "ValueError", id="value-multiline"),
        pytest.param(RuntimeError("非 ASCII 密碼=パスワード ünï"), "RuntimeError", id="runtime-non-ascii"),
        pytest.param(HarnessError("HARNESS_MANIFEST_INVALID", _CB_DETAIL),
                     "HarnessError(HARNESS_MANIFEST_INVALID)", id="harness-detail"),
        pytest.param(_cb_weird(Exception), "Exception", id="any-weird-type-name"),
    ]


def _cb_raise(exc: BaseException):
    def thrower(*_args: Any, **_kwargs: Any):
        raise exc
    return thrower


def _cb_assert_clean(items: Any) -> None:
    for item in ([items] if isinstance(items, str) else [str(value) for value in items]):
        for fragment in (*_CB_FORBIDDEN, "\n"):
            assert fragment not in item, (fragment, item)


def _cb_tree_clean(inst: Any) -> None:
    leaked = _tree_bytes(inst.root)
    for fragment in _CB_FORBIDDEN:
        assert fragment.encode() not in leaked, f"寫出的檔含 {fragment!r}"


def _cb_inject_release_read(ctx, mp, exc):
    target = _adapter()._manifest_path(Path(ctx.m.repo_root), str(ctx.side("B").release_manifest.path))
    original = Path.read_bytes

    def read_bytes(self):
        if self == target:
            raise exc
        return original(self)

    mp.setattr(Path, "read_bytes", read_bytes)


def _cb_inject_release_invalid(ctx, mp, exc):
    adapter = _adapter()
    target = adapter._manifest_path(Path(ctx.m.repo_root), str(ctx.side("B").release_manifest.path))
    text = target.read_bytes().decode("utf-8")
    real_json = adapter.json

    class _JsonProxy:
        def loads(self, value, *args, **kwargs):
            if value == text:
                raise exc
            return real_json.loads(value, *args, **kwargs)

        def __getattr__(self, name):
            return getattr(real_json, name)

    mp.setattr(adapter, "json", _JsonProxy())


def _cb_inject_load_rows(ctx, mp, exc):
    mp.setattr(_adapter(), "_read_case_rows", _cb_raise(exc))


def _cb_inject_prepare_dir(ctx, mp, exc):
    original = Path.mkdir

    def mkdir(self, *args, **kwargs):
        if self.parts[-3:] == ("contract-blackbox", "1", "source"):
            raise exc
        return original(self, *args, **kwargs)

    mp.setattr(Path, "mkdir", mkdir)


def _cb_inject_launch(ctx, mp, exc):
    ctx.bb.raise_on(BB, exc)


def _cb_inject_evaluate(ctx, mp, exc):
    mp.setattr(_adapter(), "_evaluate", _cb_raise(exc))


def _cb_selective_write(name: str, mp, exc):
    adapter = _adapter()
    original = adapter._write_new_json

    def write(path, value):
        if Path(path).name == name:
            raise exc
        return original(path, value)

    mp.setattr(adapter, "_write_new_json", write)


def _cb_inject_invariant_write(ctx, mp, exc):
    _cb_selective_write("invariant-evidence.json", mp, exc)


def _cb_inject_envelope_write(ctx, mp, exc):
    _cb_selective_write("runner-observation.json", mp, exc)


def _cb_inject_outer(ctx, mp, exc):
    mp.setattr(_adapter(), "_run_impl", _cb_raise(exc))


# 每列：id → (家族, 注入函式, 預期 note 模板（{L}＝例外標籤）, 是否為整份 notes 的唯一一筆, 預期 (status, rc))
_CB_SINKS: dict[str, tuple[str, Any, str, bool, tuple[str, Any]]] = {
    "release_read": ("oserror", _cb_inject_release_read, f"release manifest unreadable: {{L}} ({BB})", True,
                     ("INFRA_ERROR", None)),
    "release_invalid": ("valueerror", _cb_inject_release_invalid, f"release manifest is invalid: {{L}} ({BB})",
                        True, ("INFRA_ERROR", None)),
    "load_rows": ("any", _cb_inject_load_rows, f"cannot load frozen cases: {{L}} ({BB})", True,
                  ("INFRA_ERROR", None)),
    "prepare_dir": ("oserror", _cb_inject_prepare_dir, f"{BB}: cannot prepare run directory: {{L}}", False,
                    ("INFRA_ERROR", None)),
    "launch": ("any", _cb_inject_launch, f"{BB}: contract-blackbox launch failed: {{L}}", False,
               ("INFRA_ERROR", None)),
    "inspection": ("any", _cb_inject_evaluate, f"{BB}: contract-blackbox result inspection failed: {{L}}", False,
                   ("INFRA_ERROR", 0)),
    "invariant_write": ("oserror", _cb_inject_invariant_write, f"{BB}: cannot write invariant evidence: {{L}}", False,
                        ("INFRA_ERROR", 0)),
    "envelope_write": ("oserror", _cb_inject_envelope_write, f"{BB}: cannot write runner observation: {{L}}", False,
                       ("INFRA_ERROR", 0)),
    "outer_run": ("any", _cb_inject_outer, f"{BB}: contract-blackbox run: {{L}}", True, ("INFRA_ERROR", None)),
}


def _cb_cases() -> list[Any]:
    return [
        pytest.param(sink_id, payload.values[0], payload.values[1], id=f"{sink_id}-{payload.id}")
        for sink_id, (family, *_rest) in _CB_SINKS.items()
        for payload in _cb_payloads(family)
    ]


@pytest.mark.parametrize(("sink_id", "exc", "label"), _cb_cases())
def test_blackbox_exception_sinks_record_only_the_controlled_label(make_ctx, monkeypatch, sink_id, exc, label):
    """CB01～CB09（R1／R2／R3／R8）：例外 sink 的 note 精確等於受控標籤版本，整份 notes 與寫出的檔不含哨兵。"""
    _family, inject, template, unique, outcome = _CB_SINKS[sink_id]
    ctx = make_ctx(case_ids=(BB,))
    inject(ctx, monkeypatch, exc)
    inst, result = ctx.run("B")
    expected = template.replace("{L}", label)
    assert expected in result.notes, result.notes
    if unique:
        assert result.notes == (expected,)
    assert (result.status, result.rc) == outcome, result.notes
    _cb_assert_clean(list(result.notes))
    _cb_tree_clean(inst)


@pytest.mark.parametrize("sink_id", ["inspection", "invariant_write", "envelope_write"])
def test_blackbox_envelope_reason_and_notes_share_the_controlled_label(make_ctx, monkeypatch, sink_id):
    """CB06～CB08：envelope ``reason`` 取自第一筆 problem，同樣只有受控標籤（寫進報告的文字也不含例外字串）。"""
    from tools.stage3.reason_codes import HarnessError

    ctx = make_ctx(case_ids=(BB,))
    exc: BaseException = (HarnessError("HARNESS_MANIFEST_INVALID", _CB_DETAIL) if sink_id == "inspection"
                          else _cb_weird(OSError))
    label = "HarnessError(HARNESS_MANIFEST_INVALID)" if sink_id == "inspection" else "Exception"
    _CB_SINKS[sink_id][1](ctx, monkeypatch, exc)
    inst, result = ctx.run("B")
    expected = _CB_SINKS[sink_id][2].replace("{L}", label)
    assert expected in result.notes, result.notes
    if sink_id != "envelope_write":   # envelope 寫入失敗時沒有檔可讀；其餘兩列核對寫出的 reason
        reason = fb.read_envelope(inst.report_dir, BB)["reason"]
        assert reason == expected.removeprefix(f"{BB}: "), reason
        _cb_assert_clean(reason)
    _cb_tree_clean(inst)


@pytest.mark.parametrize("where", ["launch", "outer_run"])
def test_blackbox_exploding_exception_objects_do_not_change_the_outcome(make_ctx, monkeypatch, where):
    """CB10（R3）：產生標籤時讀屬性就會拋例外的例外物件，不得改變 status／rc 或讓 run_side 拋出。"""
    from tools.stage3.reason_codes import HarnessError

    class ExplodingCode(HarnessError):
        def __init__(self) -> None:
            Exception.__init__(self, _CB_DETAIL)

        @property
        def code(self):
            raise RuntimeError(_CB_DETAIL)

        def __str__(self):
            raise RuntimeError(_CB_DETAIL)

        __repr__ = __str__

    class Meta(type):
        @property
        def __name__(cls):  # type: ignore[override]
            raise RuntimeError(_CB_DETAIL)

    Weird = Meta("Weird", (Exception,), {})
    for exc, label in ((ExplodingCode(), "ExplodingCode"), (Weird(_CB_DETAIL), "Exception")):
        ctx = make_ctx(case_ids=(BB,))
        _CB_SINKS[where][1](ctx, monkeypatch, exc)
        inst, result = ctx.run("B")
        assert result.status == "INFRA_ERROR", result.notes
        expected = _CB_SINKS[where][2].replace("{L}", label)
        assert expected in result.notes, result.notes
        _cb_assert_clean(list(result.notes))


def test_blackbox_excluded_process_comm_is_sanitized(make_ctx):
    """CB11（R5）：被排除行程的 comm 只保留有界可印 ASCII，其餘 ``<withheld>``。"""
    from tools.stage3 import release_check

    ctx = make_ctx(case_ids=(BB,))
    side = ctx.side("A")
    excluded = (
        release_check.ExcludedProcess(501, _CB_DETAIL, 7000),
        release_check.ExcludedProcess(502, "(sd-pam)", 6000),
    )
    probe = fs.RecordingProbe(scan={str(side.daemon_exe): [release_check.ExeScan(pids=(), excluded=excluded)]})
    _inst, result = ctx.run("A", probe=probe, not_before=12345)
    assert result.status == "PASS", result.notes
    assert result.notes == (
        "leaked daemon scan excluded: pid=501 comm=<withheld> starttime=7000",
        "leaked daemon scan excluded: pid=502 comm=(sd-pam) starttime=6000",
    )


def test_blackbox_leaked_daemon_scan_passes_image_check_and_records_uid_evidence(
    make_ctx, monkeypatch: pytest.MonkeyPatch
):
    """2026-12-23 裁決：contract-blackbox 收尾掃描同樣先做映像檢查並把結果交給 probe，setuid 排除項留四個 UID 與理由。"""
    from tools.stage3 import release_check

    ctx = make_ctx(case_ids=(BB,))
    side = ctx.side("A")
    seen: list[tuple[str, ...]] = []

    def verified(paths: Any) -> bool:
        seen.append(tuple(paths))
        return True

    monkeypatch.setattr(release_check, "launch_images_verified", verified)
    excluded = (
        release_check.ExcludedProcess(
            501, "sudo", 13000, uids=(1000, 0, 0, 0), reason=release_check.EXCLUDE_UID_SWITCHED,
        ),
    )
    probe = fs.RecordingProbe(scan={str(side.daemon_exe): [release_check.ExeScan(pids=(), excluded=excluded)]})
    _inst, result = ctx.run("A", probe=probe, not_before=12345)
    assert result.status == "PASS", result.notes
    assert seen == [probe.match_paths[0]]
    assert probe.scan_image_checked == [True]
    assert result.notes == (
        "leaked daemon scan excluded: pid=501 comm=sudo starttime=13000 "
        "uids=1000,0,0,0 reason=uid_switched_image_verified",
    )


def test_blackbox_leaked_daemon_scan_without_image_check_does_not_accept_uid_exclusion(
    make_ctx, monkeypatch: pytest.MonkeyPatch
):
    from tools.stage3 import release_check

    ctx = make_ctx(case_ids=(BB,))
    side = ctx.side("A")
    monkeypatch.setattr(release_check, "launch_images_verified", lambda paths: False)
    excluded = (
        release_check.ExcludedProcess(
            501, "sudo", 13000, uids=(1000, 0, 0, 0), reason=release_check.EXCLUDE_UID_SWITCHED,
        ),
    )
    probe = fs.RecordingProbe(scan={str(side.daemon_exe): [release_check.ExeScan(pids=(), excluded=excluded)]})
    _inst, result = ctx.run("A", probe=probe, not_before=12345)
    assert result.status == "INFRA_ERROR"
    assert set(probe.scan_image_checked) == {False}
    assert _has_note(result, "leaked daemon unknown")
    assert not _has_note(result, "leaked daemon scan excluded")


@pytest.mark.parametrize("adapter", ["l15", "blackbox"])
def test_adapter_uses_settled_leak_scan(make_ctx, monkeypatch: pytest.MonkeyPatch, adapter: str):
    """兩個 adapter 收尾掃描遇到短暫不明要再查；查到上限仍不明才記 leaked daemon unknown。"""
    from tools.stage3 import release_check

    ctx = make_ctx(case_ids=(PLAIN if adapter == "l15" else BB,))
    clock = stage3_fakes.FakeClock()
    monkeypatch.setattr(release_check, "time", SimpleNamespace(monotonic=clock.now, sleep=clock.sleep))

    ok = release_check.ExeScan(pids=(), excluded=())
    probe = fs.RecordingProbe(scan={str(ctx.side("B").daemon_exe): [None, ok]})
    _inst, result = ctx.run("B", probe=probe)
    assert result.status == "PASS", result.notes
    assert not _has_note(result, "leaked daemon unknown")
    assert len(probe.scan_not_before) == 2

    probe = fs.RecordingProbe(scan={str(ctx.side("A").daemon_exe): [None]})
    started = clock.now()
    _inst, result = ctx.run("A", probe=probe)
    assert result.status == "INFRA_ERROR", result.notes
    assert _has_note(result, "leaked daemon unknown")
    assert len(probe.scan_not_before) == 51
    assert clock.now() - started == pytest.approx(10.0)


def _cb_direct(ctx: Ctx, m: Any, case_ids: tuple[str, ...]) -> Any:
    """直接呼叫 adapter：``run_side`` 會先以凍結 cases 擋掉未知 case id，到不了 adapter 內的 case id sink。"""
    inst = ctx.inst("B")
    return _adapter().run(m, ctx.side("B"), inst, run=ctx.runner, spawn=None, now=None,
                          probe=fs.RecordingProbe(), case_ids=case_ids)


def test_blackbox_case_id_tokens_are_withheld_in_notes_and_labels(make_ctx):
    """CB12（R5）：manifest 的 case id 是自由字串；含路徑、換行、非 ASCII 者在 note 前綴與案例清單都是 ``<withheld>``。"""
    ctx = make_ctx(case_ids=(BB,))
    result = _cb_direct(ctx, ctx.m, (_CB_DETAIL,))
    assert result.notes == ("<withheld>: case is not a contract-blackbox suite",)
    assert (result.status, result.rc) == ("INFRA_ERROR", None)
    bad_extra = _with_suite(ctx.m, extra_args=("--not-allowed",))
    result = _cb_direct(ctx, bad_extra, (BB, _CB_DETAIL))
    assert result.notes == (f"unsupported contract-blackbox extra argument: extra_args[0] ({BB}, <withheld>)",)
    _cb_assert_clean(list(result.notes))


def test_blackbox_outer_exception_note_prefix_withholds_a_free_text_case_id(make_ctx, monkeypatch):
    """CB12（R5）：外層例外 sink 的 note 前綴也經 token 標籤。"""
    ctx = make_ctx(case_ids=(BB,))
    monkeypatch.setattr(_adapter(), "_run_impl", _cb_raise(RuntimeError(_CB_DETAIL)))
    result = _cb_direct(ctx, ctx.m, (_CB_DETAIL,))
    assert result.notes == ("<withheld>: contract-blackbox run: RuntimeError",)


def test_blackbox_required_case_skipped_note_withholds_a_free_text_case_id(tmp_path):
    """CB13（R5）：``required case skipped`` 這個 problem 字串經 token 標籤（直接呼叫 ``_evaluate``）。"""
    base = "tests/contract_blackbox/test_x.py::test_y"
    report = tmp_path / "l1-results.json"
    report.write_text(json.dumps({
        "schema_version": 2, "format": "l1-results.v1", "runner": "pytest", "finished": True, "exit_code": 0,
        "collected": [base], "deselected": [], "results": [{"nodeid": base, "outcome": "skipped"}],
    }), encoding="utf-8")
    evaluation = _adapter()._evaluate(_CB_DETAIL, report, base, rc=0, timed_out=False, returned=True)
    assert "required case skipped: <withheld>" in evaluation.problems, evaluation.problems
    _cb_assert_clean(evaluation.problems)
    plain = _adapter()._evaluate(BB, report, base, rc=0, timed_out=False, returned=True)
    assert f"required case skipped: {BB}" in plain.problems, plain.problems


def test_blackbox_unsupported_platform_note_keeps_the_controlled_template(make_ctx):
    """CB14：平台不支援的固定模板不變，案例清單走 token 標籤。"""
    ctx = make_ctx(case_ids=(BB,))
    result = _cb_direct(ctx, dataclasses.replace(ctx.m, platform="windows"), (BB,))
    assert result.notes == (f"unsupported contract-blackbox platform in 5B-2: windows ({BB})",)


# ---------------------------------------------------------------- N1a 補強：每案獨立的 --basetemp


def test_blackbox_basetemp_per_case_outside_report_dir_and_removed(make_ctx):
    ctx = make_ctx(case_ids=(BB, BB2))
    inst, _ = _pass(ctx)
    report_dir = inst.report_dir.resolve()
    seen = []
    for case_id in ctx.m.case_ids:
        call = ctx.calls_for(case_id)[0]
        basetemp = fb.basetemp_of(call["argv"])
        assert basetemp and Path(basetemp).is_absolute(), call["argv"]
        path = Path(basetemp)
        # 不在報告目錄內，也不是它的祖先或等於它：roots 檔宣告它時不會被 N1a-4 拒收。
        assert path != report_dir and report_dir not in path.parents and path not in report_dir.parents
        assert not path.exists(), "案例結束後 adapter 必須移除該案的 basetemp"
        seen.append(basetemp)
    assert len(set(seen)) == len(seen), "每案必須使用各自的 basetemp"


# ---------------------------------------------------------------- N2：A 配對包的身分環境變數（design-newwork §5.2 P-11、§7.4）


PAIR_MANIFEST_ENV = "SW_STAGE3_DAEMON_PAIR_MANIFEST"


def test_blackbox_pair_env_only_on_baseline_side(make_ctx):
    """N2／P-11：只有 baseline 側的 pytest env 含 ``SW_STAGE3_DAEMON_PAIR_MANIFEST``（A 包 manifest 的絕對路徑）。

    A、B 兩側的 label 都以 ``rust`` 開頭（plan 1634-1636），所以不能用 label 判斷是哪一側；依 manifest 角色判斷。"""
    ctx = make_ctx(case_ids=(BB,))
    a_inst, _ = _pass(ctx, "A")
    b_inst, _ = _pass(ctx, "B")
    labels = [str(inst.env["SERIALWRAP_AB_LABEL"]) for inst in (a_inst, b_inst)]
    assert all(label.startswith("rust") for label in labels), labels
    assert (ctx.side("A").role, ctx.side("B").role) == ("baseline", "candidate")
    env_by_side = {str(call["side"]): call["env"] for call in ctx.runner.pytest_calls()}
    assert set(env_by_side) == {"A", "B"}
    value = env_by_side["A"].get(PAIR_MANIFEST_ENV)
    assert value, "baseline 側（A）的 pytest env 必須帶 SW_STAGE3_DAEMON_PAIR_MANIFEST"
    assert Path(value).is_absolute()
    assert Path(value).resolve() == (ctx.side("A").bundle_dir / "release-manifest.json").resolve()
    assert PAIR_MANIFEST_ENV not in env_by_side["B"], "candidate 側（B）不得帶這個環境變數（B 側不放寬，P-12）"


# ---------------------------------------------------------------- N3：contract-blackbox adapter 的 NOT_APPLICABLE（design-newwork §4）
#
# 規則：NA-1（紀錄形狀）、NA-10（A＝baseline 側跳過 a_side 與 both_sides，
# B＝candidate 側只跳過 both_sides；依 manifest 角色，不依 label）、NA-11（suite 狀態只由實際執行的案彙總）、
# NA-12（NA 案沒有身分列，verify_run_identity 不因此報錯）、NA-13 的 adapter 對應（B/B 量測兩次都以 candidate 角色產生）、
# §4.1 第 3 點（規則檔必須以單檔項目凍結在 m.tools，缺少時整側 fail closed）。
# D-PR1 起清單遷移到處置表（a_side → NA_A、both_sides → NA_BOTH），紀錄改為 v2（DP-6：處置碼＋處置檔 SHA，
# 取代 NA-2 的清單 SHA）；處置檔以單檔項目凍結在 m.tools（make_ctx 一律凍結）。
# 每列都先確認非清單案照常執行（正向前提），避免「adapter 什麼都沒跑」造成假綠。


def _assert_na_record(ctx: Ctx, report_dir: Path, case_id: str, code: str) -> None:
    """NA-1：本案只有 ``contract-blackbox/1/runner-observation.json`` 一個檔，內容恰為規定的鍵與值。

    v2 紀錄（DP-6）的處置檔 SHA 以 ``m.tools`` 凍結的處置檔計算；替身自檢已核對它與 repo 處置檔位元組相同。
    """
    case_dir = Path(report_dir) / case_id
    assert case_dir.is_dir(), f"{case_id} 必須寫出 NA 紀錄"
    assert sorted(path.name for path in case_dir.iterdir()) == [fb.RUNNER_DIR]
    run = fb.run_dir(report_dir, case_id)
    assert sorted(path.name for path in run.parent.iterdir()) == ["1"]
    assert sorted(path.name for path in run.iterdir()) == ["runner-observation.json"], (
        "NA-1：NA 紀錄不得有 source/ 或其他項目")
    expected = fb.not_applicable_record(case_id, code, Path(ctx.m.repo_root) / fb.DISPOSITION_REL)
    assert _json(run / "runner-observation.json") == expected


def _side_calls(ctx: Ctx, case_id: str) -> list[str]:
    """該案每次 pytest 呼叫的側別標記（``SW_STAGE3_SIDE``），依呼叫順序。"""
    return [str(call["side"]) for call in ctx.calls_for(case_id)]


def _identity_cases(result: Any) -> list[str]:
    return [str(row["case_id"]) for row in result.identity["runs"]]


def _combine(a_status: str, b_status: str, diff: dict[str, Any]) -> tuple[str, str | None, list[str]]:
    return ab_verdict.combine("l1.5", a_status=a_status, b_status=b_status, diff=diff, registered={})


def test_blackbox_a_side_skips_listed_cases(make_ctx):
    """NA-10、NA-11：A（baseline）側對 a_side 清單案零次 pytest 呼叫、直接寫 NA 紀錄；A 的 suite 狀態不含該案。

    a_side 案在替身中設為 failed：若 adapter 仍執行它，A 會判 FAIL、rc 為 1；A 為 PASS、rc 為 0 才證明 suite 狀態不含該案。
    """
    ctx = make_ctx(case_ids=(BB, A_SIDE))
    ctx.bb.set(A_SIDE, outcomes=("failed",))
    inst, result = ctx.run("A")
    assert ctx.side("A").role == "baseline"
    assert _side_calls(ctx, BB) == ["A"], "非清單案照常執行（正向前提）"
    assert _side_calls(ctx, A_SIDE) == [], "a_side 清單案在 A 側不得啟動 pytest"
    _assert_na_record(ctx, inst.report_dir, A_SIDE, fd.NA_A)
    assert result.status == "PASS", result.notes
    assert result.rc == 0
    assert not any(A_SIDE in str(note) for note in result.notes), result.notes


def test_blackbox_b_side_runs_a_side_listed_cases(make_ctx):
    """NA-10、NA-6：B（candidate）側不套 a_side 清單，同樣的輸入照常呼叫一次 pytest、寫一般的已執行 envelope。

    正向前提：同一 fixture、同一輸入下 A 側確實跳過該案並寫 NA 紀錄。現行 adapter 本來就照跑每一案，
    沒有這個前提時本列不能證明「只在 baseline 側跳過」。
    """
    ctx = make_ctx(case_ids=(BB, A_SIDE))
    a_inst, _ = ctx.run("A")
    assert _side_calls(ctx, A_SIDE) == [], "前提：A 側跳過 a_side 案"
    _assert_na_record(ctx, a_inst.report_dir, A_SIDE, fd.NA_A)

    b_inst, b_result = ctx.run("B")
    assert ctx.side("B").role == "candidate"
    assert _side_calls(ctx, A_SIDE) == ["B"], "B 側對 a_side 案照常呼叫一次 pytest"
    assert b_result.status == "PASS", b_result.notes
    envelope = fb.read_envelope(b_inst.report_dir, A_SIDE)
    assert envelope["verdict"] == "PASS" and "not_applicable" not in envelope
    assert (fb.run_dir(b_inst.report_dir, A_SIDE) / "source" / "l1-results.json").is_file()
    assert sorted(_identity_cases(b_result)) == sorted([BB, A_SIDE])


def test_blackbox_both_sides_skip_tool_selftest(make_ctx):
    """NA-10、NA-7：#9（both_sides，U2 工具自測）兩側都零次 pytest 呼叫、都寫 NA 紀錄；兩側 suite 狀態都不含它。"""
    ctx = make_ctx(case_ids=(BB, BOTH))
    ctx.bb.set(BOTH, outcomes=("failed",))
    for label in ("A", "B"):
        inst, result = ctx.run(label)
        _assert_na_record(ctx, inst.report_dir, BOTH, fd.NA_BOTH)
        assert result.status == "PASS", (label, result.notes)
        assert BOTH not in _identity_cases(result)
    assert _side_calls(ctx, BB) == ["A", "B"], "非清單案兩側照常執行（正向前提）"
    assert _side_calls(ctx, BOTH) == [], "both_sides 案兩側都不得啟動 pytest"


@pytest.mark.parametrize("variant", ["missing", "tree-only"])
@pytest.mark.parametrize("label", ["A", "B"])
def test_blackbox_na_requires_frozen_rules_file(make_ctx, label, variant):
    """§4.1 第 3 點：``m.tools`` 沒有 ``contracts/ab_normalization.yaml`` 的單檔凍結項 → 整側 INFRA，零次 pytest 呼叫。

    ``tree-only``：只以涵蓋 ``contracts`` 的樹項目凍結，仍不是設計要求的單檔項目 ``{path, sha256}``。
    正向前提：同一輸入、凍結項齊全時該側為 PASS。
    """
    cases = (BB, A_SIDE, BOTH)
    _pass(make_ctx(case_ids=cases), label)

    ctx = make_ctx(case_ids=cases)
    assert sum(1 for item in ctx.m.tools
               if item.path == fb.RULES_REL and isinstance(item, ab_manifest.FrozenFile)) == 1
    tools = tuple(item for item in ctx.m.tools if item.path != fb.RULES_REL)
    if variant == "tree-only":
        tree = Path(ctx.m.repo_root) / "contracts"
        tools += (ab_manifest.FrozenTree(path="contracts", tree_sha256=stage3_fakes.tree_sha256(tree)),)
    _, result = ctx.run(label, m=dataclasses.replace(ctx.m, tools=tools))
    assert result.status == "INFRA_ERROR", result.notes
    assert ctx.runner.pytest_calls() == [], "規則檔未凍結時不得啟動任何 pytest"


@pytest.mark.parametrize("labels", [("zz-arbitrary-baseline", "B"), ("B", "A")], ids=["arbitrary", "swapped"])
def test_blackbox_na_side_from_manifest_role(make_ctx, labels):
    """NA-10：A、B 依 manifest 的 side 角色判定（baseline／candidate），不依 label 字串。

    載入後以 ``dataclasses.replace`` 改 label（schema 只允許 A／B，所以在載入後替換）：baseline 側改成任意字串，
    或兩側 label 對調；NA 仍只套在 baseline 側，candidate 側照常執行 a_side 案。
    """
    ctx = make_ctx(case_ids=(BB, A_SIDE))
    baseline = dataclasses.replace(ctx.side("A"), label=labels[0])
    candidate = dataclasses.replace(ctx.side("B"), label=labels[1])
    assert (baseline.role, candidate.role) == ("baseline", "candidate")
    m = dataclasses.replace(ctx.m, sides=(baseline, candidate))
    _adapter()
    results = {}
    for side in (baseline, candidate):
        inst = fs.make_instance(m, side, round=1, base_dir=ctx.tmp / "role-out")
        result = _suites().run_side(m, side, inst, run=ctx.runner, spawn=ctx.runner.spawn, now=lambda: NOW,
                                    probe=fs.RecordingProbe())
        results[side.role] = (inst, result)
        assert result.status == "PASS", (side.role, side.label, result.notes)
    assert _side_calls(ctx, BB) == [labels[0], labels[1]], "非清單案兩側照常執行（正向前提）"
    assert _side_calls(ctx, A_SIDE) == [labels[1]], "a_side 案只在 candidate 側執行"
    _assert_na_record(ctx, results["baseline"][0].report_dir, A_SIDE, fd.NA_A)
    assert fb.read_envelope(results["candidate"][0].report_dir, A_SIDE)["verdict"] == "PASS"


def _without_identity_rows(result: Any, drop: set[str]) -> Any:
    """拿掉指定案的身分列（``runs``、``deployed_content``、``stage3_context`` 三份平行清單一起拿）。"""
    identity = dict(result.identity)
    keep = [index for index, row in enumerate(identity["runs"]) if row["case_id"] not in drop]
    for key in ("runs", "deployed_content", "stage3_context"):
        identity[key] = [result.identity[key][index] for index in keep]
    return dataclasses.replace(result, identity=identity)


def test_blackbox_na_case_has_no_identity_row(make_ctx):
    """NA-12：身分列只列實際執行的 run；A 側的 a_side 清單案沒有 ``identity["runs"]`` 列，``verify_run_identity == []``。

    判斷依據是同一份凍結清單，不依「缺身分列」推斷：非清單案缺身分列時仍報錯——
    其中一個非清單案的列被拿掉（其餘非清單案的列還在），以及全部非清單案的列都被拿掉（只剩免列的 NA 案）兩種情境。
    """
    ctx = make_ctx(case_ids=(BB, BB2, A_SIDE))
    _, result = ctx.run("A")
    assert result.status == "PASS", result.notes
    assert sorted(_identity_cases(result)) == sorted([BB, BB2]), "NA 案不得有身分列"
    rows = result.identity["runs"]
    assert len(result.identity["deployed_content"]) == len(rows) == len(result.identity["stage3_context"])
    assert ctx.verify("A", result) == []

    assert ctx.verify("A", _without_identity_rows(result, {BB2})) != [], "非清單案缺身分列時仍須報錯"
    assert ctx.verify("A", _without_identity_rows(result, {BB, BB2})) != [], "只剩 NA 案時，非清單案缺列仍須報錯"


def test_adapter_na_reports_follow_t7b_contract(make_ctx):
    """adapter 實際寫出的兩側目錄交給 ``diff_l15``：結果與 ``test_na_a_side_listed_case_ok``（D）相同。

    沒有問題；``not_applicable == {"a": {case: "NA_A"}, "b": {}}``；NA 案不進 ``a_cases``、``b_cases`` 為 PASS；
    combine（以 adapter 回傳的兩側 suite 狀態）為 PASS。必要集合另放一個非清單案作正向前提。
    """
    ctx = make_ctx(case_ids=(BB, A_SIDE))
    a_inst, a_result = ctx.run("A")
    b_inst, b_result = ctx.run("B")
    result = _diff(a_inst.report_dir, b_inst.report_dir, {BB, A_SIDE})
    assert result["integrity_problems"] == {"a": [], "b": []}
    assert result["not_applicable"] == {"a": {A_SIDE: fd.NA_A}, "b": {}}
    assert A_SIDE not in result["a_cases"]
    assert result["b_cases"][A_SIDE] == "PASS"
    assert result["differences"] == []
    assert (a_result.status, b_result.status) == ("PASS", "PASS"), (a_result.notes, b_result.notes)
    assert _combine(a_result.status, b_result.status, result)[:2] == ("PASS", None)


_DRAFT_MAPPING = {
    "field": "rx_age_s", "kind": "key", "apply_to": "non_null_number", "placeholder": "<AGE_S>",
    "reason": "N3 G1 串接測試用的草稿映射（暫存副本，不提交）",
}


def _draft_rules(path: Path) -> Path:
    """G1 的草稿規則檔：repo 規則檔加上草稿映射，其餘一字不改（design-newwork §9.1 G1）。"""
    rules = yaml.safe_load(RULES_PATH.read_bytes())
    rules["mappings"] = [*rules["mappings"], dict(_DRAFT_MAPPING)]
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(yaml.safe_dump(rules, allow_unicode=True, sort_keys=False).encode("utf-8"))
    return path


def test_g1_ab_chain_with_draft_rules(make_ctx):
    """（審查 M6）adapter 以 repo 規則檔產生 A（baseline）與 B（candidate）→ ``diff_l15(mode="ab", rules_path=草稿檔)``
    → ``combine``：NA 紀錄被接受；草稿映射生效；與同輸入、改用 repo 規則檔時的差異只在草稿映射處理的欄位。
    """
    ctx = make_ctx(case_ids=(BB, A_SIDE))
    for side, age in (("A", 1.5), ("B", 2.5)):
        ctx.bb.set(BB, side=side, calls=({"args": ("daemon", "status"),
                                          "stdout": json.dumps({"ok": True, "rx_age_s": age})},))
    a_inst, a_result = ctx.run("A")
    b_inst, b_result = ctx.run("B")
    assert (ctx.side("A").role, ctx.side("B").role) == ("baseline", "candidate")
    assert (a_result.status, b_result.status) == ("PASS", "PASS"), (a_result.notes, b_result.notes)
    draft = _draft_rules(ctx.tmp / "draft" / "ab_normalization.yaml")
    # D-PR1：NA 由處置表決定，與規則檔無關；草稿檔與 repo 規則檔都不帶已遷移的 l15_case_scope。
    assert "l15_case_scope" not in yaml.safe_load(draft.read_bytes())

    def compare(rules_path: Path) -> dict[str, Any]:
        return diff_l15(a_inst.report_dir, b_inst.report_dir, registered={}, case_changes={},
                        required_case_ids={BB, A_SIDE}, rules_path=rules_path, mode="ab", **_disposition_kwargs())

    repo_result = compare(RULES_PATH)
    draft_result = compare(draft)
    for result in (repo_result, draft_result):
        assert result["mode"] == "ab"
        assert result["integrity_problems"] == {"a": [], "b": []}
        assert result["not_applicable"] == {"a": {A_SIDE: fd.NA_A}, "b": {}}, "NA 紀錄被接受（DP-6）"
        assert result["b_cases"][A_SIDE] == "PASS"
    assert repo_result["disposition_sha256"] == draft_result["disposition_sha256"]

    mapped = [item for item in repo_result["differences"] if item["path"].rsplit(".", 1)[-1] == "rx_age_s"]
    assert mapped and all(item["case"] == BB for item in mapped), repo_result["differences"]
    assert [item for item in repo_result["differences"] if item not in mapped] == draft_result["differences"]
    assert draft_result["differences"] == [], "草稿映射生效"
    assert set(repo_result) == set(draft_result)
    changed = {key for key in repo_result if repo_result[key] != draft_result[key]}
    assert changed <= {"differences", "ok", "rules_sha256"}, changed

    repo_verdict = _combine(a_result.status, b_result.status, repo_result)
    draft_verdict = _combine(a_result.status, b_result.status, draft_result)
    assert draft_verdict[:2] == ("PASS", None), draft_verdict
    assert repo_verdict[0] == "FAIL", repo_verdict
    assert repo_verdict[2] and all("rx_age_s" in note for note in repo_verdict[2]), repo_verdict[2]


def test_g1_bb_chain(make_ctx):
    """NA-13 的 adapter 對應：B/B 量測兩次都以 candidate 角色產生 → ``diff_l15(mode="bb")`` → ``combine``。

    a_side 案兩側都有執行結果並逐案比較（第 2 次注入一個值差異）；both_sides（#9）兩側都是 NA；
    combine 為 ``INFRA_ERROR``，note 含 ``bb-mode diff is measurement only``（量測專用）。
    """
    cases = (BB, A_SIDE, BOTH)
    ctx = make_ctx(case_ids=cases)
    ctx.bb.set(A_SIDE, side="B", round=2, calls=({"args": ("daemon", "status"),
                                                   "stdout": json.dumps({"ok": True, "state": "ATTACHED"})},))
    assert ctx.side("B").role == "candidate"
    first_inst, first = ctx.run("B", round=1)
    second_inst, second = ctx.run("B", round=2)
    assert (first.status, second.status) == ("PASS", "PASS"), (first.notes, second.notes)
    assert [call["round"] for call in ctx.calls_for(A_SIDE)] == ["1", "2"], "a_side 案在 candidate 角色兩次都執行"
    assert ctx.calls_for(BOTH) == [], "both_sides 案兩次都不執行"
    for inst in (first_inst, second_inst):
        _assert_na_record(ctx, inst.report_dir, BOTH, fd.NA_BOTH)

    result = diff_l15(first_inst.report_dir, second_inst.report_dir, registered={}, case_changes={},
                      required_case_ids=set(cases), rules_path=RULES_PATH, mode="bb", **_disposition_kwargs())
    assert result["mode"] == "bb"
    assert result["integrity_problems"] == {"a": [], "b": []}
    assert result["not_applicable"] == {"a": {BOTH: fd.NA_BOTH}, "b": {BOTH: fd.NA_BOTH}}
    assert result["a_cases"][A_SIDE] == "PASS" and result["b_cases"][A_SIDE] == "PASS"
    assert [(item["case"], item["path"]) for item in result["differences"]] == [(A_SIDE, "call[0].state")]
    verdict = _combine(first.status, second.status, result)
    assert verdict[0] == "INFRA_ERROR", verdict
    assert any("bb-mode diff is measurement only" in note for note in verdict[2]), verdict


# ---------------------------------------------------------------- Stage 3 D-PR1：受測元件 source_commit_build（機制設計 r4 DP-12、§3 T-41）
#
# 消費端：比較器依處置列的 ``artifact_under_test`` 讀 B 側 run 的 ``source/source-build.json``（S-G），
# dev bundle 的 ``git_revision`` 必須等於 B release manifest 的 ``git_revision``。生產端（S-G）屬 D-PR3，
# 本節以合成檔測（寫入 run 目錄並列入 envelope 的 ``source_files``）。

import fakes_disposition as fd

_SOURCE_BUILD_REL = fd.SOURCE_BUILD_REL


def _write_source_build(run: Path, revision: str) -> None:
    fd.write_source_build(run, revision)


@pytest.mark.parametrize("variant", ["mismatch", "missing", "match"])
def test_source_commit_build_requires_matching_revision(tmp_path, variant):
    """T-41（DP-12）：``artifact_under_test`` 含 ``source_commit_build`` 的案，dev bundle manifest 的 ``git_revision``
    ≠ B manifest 的／缺 ``source-build.json``（現況）→ 該列不解決，記 ``source commit mismatch: <case>``、B 側 integrity=false；
    相等 → 通過。

    以 FULL 的 blackbox 案在處置表標 NA_A＋``daemon=source_commit_build``（與 #45 同形，但不帶 EL-2，免分段）。
    """
    mod = importlib.import_module("tools.stage3.disposition")
    lock = fd.load_lock()
    target = (fd.LINUX_L15, "linux", BB)
    rows = fd.replace_row(fd.rows_for(lock), *target, **fd.na_a_fields(),
                          artifact_under_test={"daemon": "source_commit_build", "cli": "release"})
    path = tmp_path / "disposition.yaml"
    fd.write(path, fd.document(rows))
    table = mod.load_disposition(path, lock=lock, case_runners=fd.case_runners())

    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    fd.write_na_run_v2(a_dir, BB, runner="contract-blackbox", disposition=fd.NA_A, disposition_sha256=table.sha256)
    plain = {"argv": ["serialwrap", "session", "list"], "rc": 0, "response": {"ok": True, "sessions": []}}
    run = fakes_ab_diff.write_run(b_dir, BB, side="b", runner="contract-blackbox", calls=[plain])
    b_revision = _json(run / "source" / "release-manifest.json")["git_revision"]
    if variant != "missing":
        _write_source_build(run, b_revision if variant == "match" else "f" * 40)
        assert (run / _SOURCE_BUILD_REL).is_file()

    result = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids={BB}, rules_path=RULES_PATH,
                      disposition=table, exit_id=fd.LINUX_L15, platform="linux")

    problem = f"source commit mismatch: {BB}"
    if variant == "match":
        assert not any(problem in item for item in _problems(result, "b")), result["integrity_problems"]
        assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
        assert result["b_cases"] == {BB: "PASS"}
        assert _combine("PASS", "PASS", result)[:2] == ("PASS", None)
    else:
        assert any(problem in item for item in _problems(result, "b")), result["integrity_problems"]
        assert result["integrity"]["b"] is False
        assert _combine("PASS", "PASS", result)[0] != "PASS"


_DPR12_A_REVISION = "a" * 40
_FIXTURE_B_REVISION = "0" * 40  # fakes_ab_diff 的 release manifest 預設 git_revision


@pytest.mark.parametrize("variant", ["a_side_matches_b", "a_side_matches_own_only", "b_manifest_missing"])
def test_source_commit_build_compares_b_revision(tmp_path, variant):
    """編排者 2026-12-21 裁定第 3 點（DP-12 原文）：某側有 ``source_commit_build`` 元件時，該元件所屬 dev bundle 的
    ``git_revision`` 必須等於 **B** 側已核實 release manifest 的 ``git_revision``（不是本側自己的）；B 側沒有已核實的
    release manifest → 判不符（``source commit mismatch: <case>``）。

    T-41 只測 NA_A 單側（B 側 dev bundle 與 B 的 revision 比）。本測試以 FULL 案標
    ``artifact_under_test={daemon: release, cli: source_commit_build}``（處置表只限制 daemon 的 source_commit_build
    為 NA_A）讓 A 側也執行；A 側 release manifest 的 ``git_revision`` 與 B 不同：
    A 的 dev bundle 等於 B → 通過；只等於 A 自己的 → 不符；B 側缺 release manifest → A 側不符。
    """
    mod = importlib.import_module("tools.stage3.disposition")
    lock = fd.load_lock()
    target = (fd.LINUX_L15, "linux", BB)
    rows = fd.replace_row(fd.rows_for(lock), *target,
                          artifact_under_test={"daemon": "release", "cli": "source_commit_build"})
    path = tmp_path / "disposition.yaml"
    fd.write(path, fd.document(rows))
    table = mod.load_disposition(path, lock=lock, case_runners=fd.case_runners())
    assert fd.code_of(table.rows[target]) == fd.FULL
    assert table.rows[target].source_built_components() == ("cli",)

    plain = {"argv": ["serialwrap", "session", "list"], "rc": 0, "response": {"ok": True, "sessions": []}}
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    a_run = fakes_ab_diff.write_run(a_dir, BB, side="a", runner="contract-blackbox", calls=[plain],
                                    release_manifest_overrides={"git_revision": _DPR12_A_REVISION})
    b_missing = ("source/release-manifest.json",) if variant == "b_manifest_missing" else ()
    b_run = fakes_ab_diff.write_run(b_dir, BB, side="b", runner="contract-blackbox", calls=[plain], missing=b_missing)
    assert _json(a_run / "source" / "release-manifest.json")["git_revision"] == _DPR12_A_REVISION
    if b_missing:
        assert not (b_run / "source" / "release-manifest.json").exists()
    else:
        assert _json(b_run / "source" / "release-manifest.json")["git_revision"] == _FIXTURE_B_REVISION
    a_dev = _FIXTURE_B_REVISION if variant == "a_side_matches_b" else _DPR12_A_REVISION
    fd.write_source_build(a_run, a_dev, component="cli")
    fd.write_source_build(b_run, _FIXTURE_B_REVISION, component="cli")

    result = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids={BB}, rules_path=RULES_PATH,
                      disposition=table, exit_id=fd.LINUX_L15, platform="linux")

    problem = f"source commit mismatch: {BB}"
    if variant == "a_side_matches_b":
        for side in ("a", "b"):
            assert not any(problem in item for item in _problems(result, side)), result["integrity_problems"]
        assert result["integrity"] == {"a": True, "b": True}, result["integrity_problems"]
        assert _combine("PASS", "PASS", result)[:2] == ("PASS", None)
        return
    assert any(problem in item for item in _problems(result, "a")), result["integrity_problems"]
    assert result["integrity"]["a"] is False
    assert _combine("PASS", "PASS", result)[0] != "PASS"
    if variant == "a_side_matches_own_only":
        assert not any(problem in item for item in _problems(result, "b")), result["integrity_problems"]
        assert result["integrity"]["b"] is True, result["integrity_problems"]


_MALFORMED_REVISIONS = {"list": [], "dict": {}}


@pytest.mark.parametrize("variant", sorted(_MALFORMED_REVISIONS))
def test_source_commit_build_malformed_b_revision_is_mismatch(tmp_path, variant):
    """審查 STAGE3-d0b54f7-1（DP-12）：B 側已核實 release manifest 的 ``git_revision`` 不是字串（``[]``／``{}``）時，
    比較器必須判不符（兩側都記 ``source commit mismatch: <case>``），不得在型別檢查前因不可雜湊而拋例外。

    處置列同 ``test_source_commit_build_compares_b_revision``（FULL＋``cli=source_commit_build``，A 側也執行）；
    兩側 dev bundle 的 revision 都寫成合法 hex，唯一的毛病是 B manifest 的 ``git_revision`` 型別。
    """
    mod = importlib.import_module("tools.stage3.disposition")
    lock = fd.load_lock()
    target = (fd.LINUX_L15, "linux", BB)
    rows = fd.replace_row(fd.rows_for(lock), *target,
                          artifact_under_test={"daemon": "release", "cli": "source_commit_build"})
    path = tmp_path / "disposition.yaml"
    fd.write(path, fd.document(rows))
    table = mod.load_disposition(path, lock=lock, case_runners=fd.case_runners())
    assert table.rows[target].source_built_components() == ("cli",)

    malformed = _MALFORMED_REVISIONS[variant]
    plain = {"argv": ["serialwrap", "session", "list"], "rc": 0, "response": {"ok": True, "sessions": []}}
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    a_run = fakes_ab_diff.write_run(a_dir, BB, side="a", runner="contract-blackbox", calls=[plain])
    b_run = fakes_ab_diff.write_run(b_dir, BB, side="b", runner="contract-blackbox", calls=[plain],
                                    release_manifest_overrides={"git_revision": malformed})
    assert _json(b_run / "source" / "release-manifest.json")["git_revision"] == malformed
    fd.write_source_build(a_run, _FIXTURE_B_REVISION, component="cli")
    fd.write_source_build(b_run, _FIXTURE_B_REVISION, component="cli")

    result = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids={BB}, rules_path=RULES_PATH,
                      disposition=table, exit_id=fd.LINUX_L15, platform="linux")

    problem = f"source commit mismatch: {BB}"
    for side in ("a", "b"):
        assert any(problem in item for item in _problems(result, side)), result["integrity_problems"]
    assert result["integrity"] == {"a": False, "b": False}, result["integrity_problems"]
    assert _combine("PASS", "PASS", result)[0] != "PASS"


@pytest.mark.parametrize("variant", sorted(_MALFORMED_REVISIONS))
def test_malformed_b_revision_without_source_build_does_not_raise(tmp_path, variant):
    """審查 STAGE3-d0b54f7-1：B 側 revision 的取值在比較器內無條件執行，因此沒有 ``source_commit_build`` 的段，
    B manifest 的 ``git_revision`` 為 ``[]``／``{}`` 時也不得拋例外，且不得冒出 ``source commit mismatch``。
    """
    mod = importlib.import_module("tools.stage3.disposition")
    lock = fd.load_lock()
    target = (fd.LINUX_L15, "linux", BB)
    path = tmp_path / "disposition.yaml"
    fd.write(path, fd.document(fd.rows_for(lock)))
    table = mod.load_disposition(path, lock=lock, case_runners=fd.case_runners())
    assert table.rows[target].source_built_components() == ()

    malformed = _MALFORMED_REVISIONS[variant]
    plain = {"argv": ["serialwrap", "session", "list"], "rc": 0, "response": {"ok": True, "sessions": []}}
    a_dir, b_dir = tmp_path / "a", tmp_path / "b"
    fakes_ab_diff.write_run(a_dir, BB, side="a", runner="contract-blackbox", calls=[plain])
    b_run = fakes_ab_diff.write_run(b_dir, BB, side="b", runner="contract-blackbox", calls=[plain],
                                    release_manifest_overrides={"git_revision": malformed})
    assert _json(b_run / "source" / "release-manifest.json")["git_revision"] == malformed

    result = diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids={BB}, rules_path=RULES_PATH,
                      disposition=table, exit_id=fd.LINUX_L15, platform="linux")

    problem = f"source commit mismatch: {BB}"
    for side in ("a", "b"):
        assert not any(problem in item for item in _problems(result, side)), result["integrity_problems"]


# ---------------------------------------------------------------- Stage 3 D-PR3（機制設計 r4 §2.③ ID-3、ID-4、DP-12，S-E、S-G、S-H、S-I、S-J）


def _d3_freeze(ctx: Ctx, fields: dict[str, dict[str, Any]], **values: Any) -> Any:
    """改寫假 repo 的處置檔（``{case_id: 欄位}`` 套在 Linux L1.5 列）並重新凍結進 ``ctx.m``；``values`` 為其他欄位。"""
    rows = fd.rows_for(fd.load_lock())
    for case_id, row in fields.items():
        rows = fd.replace_row(rows, fd.LINUX_L15, "linux", case_id, **row)
    data = fd.write(Path(ctx.m.repo_root) / fb.DISPOSITION_REL, fd.document(rows))
    kept = tuple(item for item in ctx.m.tools if item.path != fb.DISPOSITION_REL)
    frozen = ab_manifest.FrozenFile(path=fb.DISPOSITION_REL, sha256=_sha256(data))
    ctx.m = dataclasses.replace(ctx.m, tools=(*kept, frozen), **values)
    return ctx.m


def test_blackbox_case_without_identity_row_violation(make_ctx):
    """T-38（ID-4）：已執行的案沒有任何 daemon 身分列 → ``daemon identity missing: <case>``；有列的案不被點名。

    正向前提：兩側每案都有一列 → 無違規，身分檔列為 run 的來源檔，路徑經 ``SW_STAGE3_DAEMON_ID_LOG`` 逐案指定。
    零列分兩種形狀：0 位元組檔、沒有檔。產品 FAIL 的案同樣記違規，但 FAIL 不得因此降級。
    另驗 S-H：只有 auxiliary 列不算已核對；auxiliary 列不參與判定；沒有 role 的列一律當受測 daemon。
    """
    ctx = make_ctx(case_ids=(BB, BB2))
    for label in ("A", "B"):
        inst, result = _pass(ctx, label)
        assert ctx.verify(label, result) == []
        for case_id in ctx.m.case_ids:
            path = ctx.run_dir(inst, case_id) / fb.DAEMON_IDENTITY_REL
            call = ctx.calls_for(case_id)[-1]
            assert call["env"].get(fb.DAEMON_ID_LOG_ENV) == str(path.resolve()), (label, case_id)
            sources = json.dumps(_json(ctx.run_dir(inst, case_id) / "runner-observation.json"))
            assert path.is_file() and _sha256(path.read_bytes()) in sources, (label, case_id)
        assert fb.DAEMON_ID_LOG_ENV not in inst.env, "inst.env 本身不得被修改"

    problem = f"daemon identity missing: {BB}"
    round_ = 1
    for label in ("A", "B"):
        for rows in ((), None):
            round_ += 1
            ctx.bb.set(BB, side=label, daemon_rows=rows)
            _, result = ctx.run(label, round=round_)
            violations = ctx.verify(label, result)
            assert problem in violations, (label, rows, violations)
            assert not any(BB2 in item for item in violations), violations
        round_ += 1
        ctx.bb.set(BB, side=label, daemon_rows=(), outcomes=("failed",))
        _, result = ctx.run(label, round=round_)
        assert result.status == "FAIL", result.notes
        assert problem in ctx.verify(label, result)
        ctx.bb.set(BB, side=label, daemon_rows=fs.AUTO, outcomes=None)

    side = ctx.side("A")
    good = {**fs.live_row(side.bundle_dir), "role": "under_test"}
    foreign = {**fs.launcher_row(ctx.side("B").bundle_dir, in_install=False), "role": "auxiliary"}
    undeclared = {key: value for key, value in foreign.items() if key != "role"}
    for rows, expected in (
        ((good, foreign), set()),
        ((foreign,), {problem, f"deployed daemon unmeasured: {BB}"}),
        ((good, undeclared), {f"daemon implementation mismatch: {BB}"}),
        ((good, {**foreign, "role": "under_test"}), {f"daemon implementation mismatch: {BB}"}),
    ):
        round_ += 1
        ctx.bb.set(BB, side="A", daemon_rows=rows)
        _, result = ctx.run("A", round=round_)
        violations = ctx.verify("A", result)
        assert bool(violations) == bool(expected) and (not expected or expected & set(violations)), (rows, violations)


def test_source_commit_build_identity_uses_build_dir(make_ctx, tmp_path):
    """T-42（DP-12、ID-3）：處置列登記 ``daemon=source_commit_build`` 的案，受測 daemon 位於本次建置目錄 → 不記
    ``daemon implementation mismatch: <case>``；建置目錄取自本次 run 的 dev bundle 建置紀錄（S-G）。

    形狀同 s24-upd-rollback-cross-stage：NA_A，A 側不執行、B 側執行；daemon 由 dev bundle 啟動，所以不在本側安裝目錄內。
    反例：daemon 在建置目錄外（含目錄名稱以建置目錄為前綴的另一個 bundle）、沒有建置紀錄、
    以及受測物是 release 的案卻由建置目錄啟動，都必須記不符。
    """
    ctx = make_ctx(case_ids=(BB, BB2))
    _d3_freeze(ctx, {BB: {**fd.na_a_fields(),
                          "artifact_under_test": {"daemon": "source_commit_build", "cli": "release"}}})
    build = stage3_fakes.make_bundle(tmp_path / "dev" / "bundle").resolve()
    other = stage3_fakes.make_bundle(tmp_path / "dev" / "bundle-other").resolve()
    record = fb.source_build_row(build, component="daemon")

    def row(bundle: Path) -> dict[str, Any]:
        return {**fs.launcher_row(bundle, in_install=False), "role": "under_test"}

    def verify(round_: int) -> list[str]:
        _, result = ctx.run("B", round=round_)
        assert result.status in {"PASS", "INFRA_ERROR"}, result.notes
        return ctx.verify("B", result)

    mismatch = f"daemon implementation mismatch: {BB}"
    ctx.bb.set(BB, side="B", daemon_rows=(row(build),), source_builds=(record,))
    inst, result = _pass(ctx, "B")
    assert ctx.calls_for(BB)[-1]["env"].get(fb.SOURCE_BUILD_LOG_ENV), "建置紀錄的路徑由 adapter 指定"
    run = ctx.run_dir(inst, BB)
    assert _json(run / "source" / "source-build.json") == {
        "schema_version": "stage3-source-build.v1", "bundles": [record]}
    # 比較器只採信列在 envelope ``source_files`` 且 SHA 相符的建置紀錄（DP-12）。
    listed = {item["path"]: item["sha256"] for item in _json(run / "runner-observation.json")["source_files"]}
    assert listed.get("source/source-build.json") == _sha256((run / "source" / "source-build.json").read_bytes())
    assert ctx.verify("B", result) == []

    ctx.bb.set(BB, side="B", daemon_rows=(row(other),), source_builds=(record,))
    assert mismatch in verify(2), "建置目錄外的 daemon 不得通過"
    ctx.bb.set(BB, side="B", daemon_rows=(row(build), row(other)), source_builds=(record,))
    assert mismatch in verify(3), "每一筆受測 daemon 都要在建置目錄內"
    ctx.bb.set(BB, side="B", daemon_rows=(row(build),), source_builds=())
    assert mismatch in verify(4), "沒有建置紀錄時無從證明，不得通過"

    ctx.bb.set(BB, side="B", daemon_rows=(row(build),), source_builds=(record,))
    ctx.bb.set(BB2, side="B", daemon_rows=(row(build),), source_builds=(record,))
    assert f"daemon implementation mismatch: {BB2}" in verify(5), "受測物為 release 的案不得改用建置目錄核對"


_D3_VM = {"image_id": None, "vm_id": "vm-stage3-privileged-01"}


@pytest.mark.parametrize("variant", ["match", "mismatch", "missing_non_default"])
def test_execution_environment_evidence_matches_location(make_ctx, tmp_path, monkeypatch, variant):
    """C-2（S-I）：非預設執行地點必須有環境佐證（映像 ID 或 VM ID、旗標摘要），且與 ``m.execution_location`` 一致；
    不一致或缺漏 → 該段 INFRA，不得當成有效證據。預設地點不要求。

    每個參數都先以同一份 manifest 配上相符的佐證跑過 PASS，INFRA 只可能來自佐證。
    """
    ctx = make_ctx(case_ids=(BB,))
    evidence = tmp_path / "execution-evidence.json"
    monkeypatch.delenv(fb.EXECUTION_EVIDENCE_ENV, raising=False)
    _pass(ctx, "B")

    _d3_freeze(ctx, {BB: {"execution_location": "EL-2"}}, execution_location="EL-2")
    monkeypatch.setenv(fb.EXECUTION_EVIDENCE_ENV, str(evidence))
    document = fb.write_execution_evidence(evidence, "EL-2")
    round_ = 2
    inst, result = _pass(ctx, "B", round=round_)
    if variant == "match":
        for location, overrides in (("EL-2", {}), ("EL-3", _D3_VM)):
            _d3_freeze(ctx, {BB: {"execution_location": location}}, execution_location=location)
            document = fb.write_execution_evidence(evidence, location, **overrides)
            for label in ("A", "B"):
                round_ += 1
                inst, result = _pass(ctx, label, round=round_)
                recorded = json.dumps(result.identity) + "".join(
                    path.read_text(encoding="utf-8") for path in sorted(inst.report_dir.glob("*.json")))
                for key in ("image_id", "vm_id", "flags_sha256"):
                    assert document.get(key) is None or document[key] in recorded, (
                        f"{label} 側報告沒有記下環境佐證 {key}（EL-5）")
        return

    def write(**overrides: Any) -> None:
        fb.write_execution_evidence(evidence, **{"location": "EL-2", **overrides})

    broken = {
        "mismatch": [
            lambda: write(location="EL-1"),
            lambda: write(location="EL-3"),
        ],
        "missing_non_default": [
            lambda: monkeypatch.delenv(fb.EXECUTION_EVIDENCE_ENV),
            lambda: evidence.unlink(),
            lambda: write(image_id=None),
            lambda: write(flags_sha256=None),
            lambda: evidence.write_text("{", encoding="utf-8"),
        ],
    }[variant]
    for index, damage in enumerate(broken):
        write()
        monkeypatch.setenv(fb.EXECUTION_EVIDENCE_ENV, str(evidence))
        damage()
        for label in ("A", "B"):
            round_ += 1
            _, result = ctx.run(label, round=round_)
            assert result.status == "INFRA_ERROR", (variant, index, label, result.status, result.notes)


@pytest.mark.parametrize("variant", ["ok", "over_load", "missing_load", "bad_type", "nan", "has_image_id", "missing_file"])
def test_quiet_window_evidence(make_ctx, tmp_path, monkeypatch, variant):
    """F-6（S-I、EL-4 本機靜默窗）：佐證是 ``cpu_count`` 與 ``loadavg_1m_start``，且起始負載不高於 CPU 數。

    EL-4 在本機執行，沒有映像或 VM：出現 ``image_id``、``vm_id``、``flags_sha256``（即使是 null）一律拒收。
    每個反例都先以同一份 manifest 配上合格佐證跑過 PASS；被拒時兩側都是 INFRA 且沒有啟動任何子行程。
    EL-2、EL-3 規則不變：仍要求映像或 VM 識別與旗標摘要，不接受 EL-4 的欄位。
    """
    ctx = make_ctx(case_ids=(BB,))
    evidence = tmp_path / "execution-evidence.json"
    monkeypatch.setenv(fb.EXECUTION_EVIDENCE_ENV, str(evidence))
    quiet = {"schema_version": fb.EXECUTION_EVIDENCE_SCHEMA, "execution_location": "EL-4",
             "cpu_count": 24, "loadavg_1m_start": 1.25}

    def write(document: dict[str, Any], *drop: str) -> None:
        kept = {key: value for key, value in document.items() if key not in drop}
        evidence.write_text(json.dumps(kept), encoding="utf-8")

    _d3_freeze(ctx, {BB: {"execution_location": "EL-4"}}, execution_location="EL-4")
    accepted = [quiet, {**quiet, "loadavg_1m_start": 0}, {**quiet, "cpu_count": 2, "loadavg_1m_start": 2.0}]
    round_ = 0
    for document in accepted if variant == "ok" else accepted[:1]:
        write(document)
        for label in ("A", "B"):
            round_ += 1
            _, result = _pass(ctx, label, round=round_)
            recorded = result.identity["execution_environment"]
            assert recorded == {"execution_location": "EL-4", "cpu_count": document["cpu_count"],
                                "loadavg_1m_start": document["loadavg_1m_start"],
                                "evidence_sha256": _sha256(evidence.read_bytes())}
    if variant == "ok":
        for location, overrides in (("EL-2", {}), ("EL-3", _D3_VM)):
            _d3_freeze(ctx, {BB: {"execution_location": location}}, execution_location=location)
            fb.write_execution_evidence(evidence, location, **overrides)
            round_ += 1
            _pass(ctx, "B", round=round_)
            for extra in ({"cpu_count": 24, "loadavg_1m_start": 1.25}, {"cpu_count": 24}):
                fb.write_execution_evidence(evidence, location, **overrides, **extra)
                round_ += 1
                assert ctx.run("B", round=round_)[1].status == "INFRA_ERROR", (location, extra)
            write({**quiet, "execution_location": location})
            round_ += 1
            assert ctx.run("B", round=round_)[1].status == "INFRA_ERROR", location
        return

    broken = {
        "over_load": [lambda: write({**quiet, "loadavg_1m_start": 24.01}),
                      lambda: write({**quiet, "cpu_count": 1, "loadavg_1m_start": 1.5})],
        "missing_load": [lambda: write(quiet, "loadavg_1m_start"), lambda: write(quiet, "cpu_count"),
                         lambda: write({**quiet, "loadavg_1m_start": None}),
                         lambda: write({**quiet, "cpu_count": None})],
        "bad_type": [lambda: write({**quiet, "cpu_count": True}), lambda: write({**quiet, "cpu_count": 24.0}),
                     lambda: write({**quiet, "cpu_count": "24"}), lambda: write({**quiet, "cpu_count": 0}),
                     lambda: write({**quiet, "cpu_count": -1}), lambda: write({**quiet, "loadavg_1m_start": "1.25"}),
                     lambda: write({**quiet, "loadavg_1m_start": False}),
                     lambda: write({**quiet, "loadavg_1m_start": -0.5}),
                     lambda: write({**quiet, "loadavg_1m_start": [1.25]})],
        "nan": [lambda: write({**quiet, "loadavg_1m_start": float("nan")}),
                lambda: write({**quiet, "loadavg_1m_start": float("inf")}),
                lambda: write({**quiet, "loadavg_1m_start": float("-inf")}),
                lambda: write({**quiet, "loadavg_1m_start": 10 ** 400, "cpu_count": 10 ** 401})],
        "has_image_id": [lambda: write({**quiet, "image_id": "sha256:" + "e" * 64}),
                         lambda: write({**quiet, "vm_id": "vm-stage3-01"}),
                         lambda: write({**quiet, "flags_sha256": "f" * 64}),
                         lambda: write({**quiet, "image_id": None}), lambda: write({**quiet, "unknown": 1})],
        "missing_file": [lambda: evidence.unlink(), lambda: monkeypatch.delenv(fb.EXECUTION_EVIDENCE_ENV)],
    }[variant]
    for index, damage in enumerate(broken):
        write(quiet)
        monkeypatch.setenv(fb.EXECUTION_EVIDENCE_ENV, str(evidence))
        damage()
        for label in ("A", "B"):
            round_ += 1
            before = len(ctx.runner.calls)
            _, result = ctx.run(label, round=round_)
            assert result.status == "INFRA_ERROR", (variant, index, label, result.notes)
            assert any("execution environment evidence" in note for note in result.notes), result.notes
            assert len(ctx.runner.calls) == before, "佐證不合格時不得啟動任何子行程"


def test_blackbox_child_env_carries_side_identity(make_ctx):
    """S-E、S-J：pytest 子行程的 daemon 身分變數由 adapter 依 manifest 逐側指定，不採用繼承來的值。

    ``SW_STAGE3_DAEMON_ROLE`` 只能由測試的白名單呼叫點宣告；從外層帶進來的 ``auxiliary`` 會讓受測 daemon 不被核對，
    所以必須移除。
    """
    ctx = make_ctx(case_ids=(BB,))
    inherited = {fb.SIDE_ROLE_ENV: "candidate-of-other-run", fb.DAEMON_IMPLEMENTATION_ENV: "other",
                 fb.DAEMON_ID_LOG_ENV: "/nonexistent/other.ndjson", fb.SOURCE_BUILD_LOG_ENV: "/nonexistent/build.ndjson",
                 "SW_STAGE3_DAEMON_ROLE": "auxiliary"}
    for label, role, implementation in (("A", "baseline", "python"), ("B", "candidate", "rust")):
        inst = ctx.inst(label)
        ctx._insts[(label, 1)] = dataclasses.replace(inst, env={**inst.env, **inherited})
        inst, result = _pass(ctx, label)
        assert ctx.verify(label, result) == []
        env = ctx.calls_for(BB)[-1]["env"]
        source = ctx.run_dir(inst, BB).resolve() / "source"
        assert env[fb.SIDE_ROLE_ENV] == role
        assert env[fb.DAEMON_IMPLEMENTATION_ENV] == implementation
        assert env[fb.DAEMON_ID_LOG_ENV] == str(source / "daemon-identity.ndjson")
        assert env[fb.SOURCE_BUILD_LOG_ENV] == str(source / "source-build.ndjson")
        assert "SW_STAGE3_DAEMON_ROLE" not in env
        assert result.identity["runs"][0]["artifacts"]["daemon"]["implementation"] == implementation


@pytest.mark.parametrize("log", ["daemon_identity", "source_build"])
def test_blackbox_unreadable_evidence_row_fails_closed(make_ctx, log):
    """ID-4、S-G：身分檔或建置紀錄有讀不懂的列（例如寫到一半）→ 該案 INFRA，不得只採用讀得懂的列；產品 FAIL 不降級。"""
    ctx = make_ctx(case_ids=(BB,))
    env_name, note = {
        "daemon_identity": (fb.DAEMON_ID_LOG_ENV, "daemon identity evidence is invalid"),
        "source_build": (fb.SOURCE_BUILD_LOG_ENV, "source build log is invalid"),
    }[log]
    ctx.bb.set(BB, source_builds=(fb.source_build_row(ctx.side("B").bundle_dir, component="cli"),))
    _, clean = _pass(ctx, "B")
    assert ctx.verify("B", clean) == []

    def truncated(argv, *, env=None, **kwargs):
        outcome = ctx.runner(argv, env=env, **kwargs)
        with open(env[env_name], "ab") as handle:
            handle.write(b'{"role":"under_test","pid":')
        return outcome

    for round_, outcomes, status in ((2, None, "INFRA_ERROR"), (3, ("failed",), "FAIL")):
        ctx.bb.set(BB, side="B", round=round_, outcomes=outcomes,
                   source_builds=(fb.source_build_row(ctx.side("B").bundle_dir, component="cli"),))
        inst = ctx.inst("B", round_)
        result = _suites().run_side(ctx.m, ctx.side("B"), inst, run=truncated, spawn=ctx.runner.spawn,
                                    now=lambda: NOW, probe=fs.RecordingProbe())
        assert result.status == status, result.notes
        assert _note_for(result, BB, note), result.notes
        if log == "daemon_identity":
            assert f"daemon implementation mismatch: {BB}" in ctx.verify("B", result)
        else:
            assert not (ctx.run_dir(inst, BB) / "source" / "source-build.json").exists()


def test_execution_environment_evidence_covers_bridge_runner(make_ctx, tmp_path, monkeypatch):
    """C-2（S-I）：bridge 與 contract-blackbox 用同一份環境佐證；缺漏時兩個 runner 都不啟動任何子行程。"""
    ctx = make_ctx(case_ids=(fs.PLAIN_CASE, BB))
    _d3_freeze(ctx, {case_id: {"execution_location": "EL-2"} for case_id in ctx.m.case_ids}, execution_location="EL-2")
    monkeypatch.delenv(fb.EXECUTION_EVIDENCE_ENV, raising=False)
    _, missing = ctx.run("B")
    assert missing.status == "INFRA_ERROR"
    assert ctx.runner.calls == [], "佐證缺漏時不得啟動任何子行程"
    assert "execution_environment" not in missing.identity

    evidence = tmp_path / "evidence.json"
    document = fb.write_execution_evidence(evidence, "EL-2")
    monkeypatch.setenv(fb.EXECUTION_EVIDENCE_ENV, str(evidence))
    _, result = _pass(ctx, "B", round=2)
    assert {row["case_id"] for row in result.identity["runs"]} == set(ctx.m.case_ids)
    assert result.identity["execution_environment"] == {
        "execution_location": "EL-2", "image_id": document["image_id"], "flags_sha256": document["flags_sha256"],
        "evidence_sha256": _sha256(evidence.read_bytes())}


# ---------------------------------------------------------------- Stage 3 N-03：``daemonless``（案例處置設計 §ID-4）
#
# 已執行的案零列 → ``daemon identity missing``；例外是處置表標 ``daemonless: true`` 的案（零列不記違規、案結果註記
# ``daemonless``）。有列時照常核對；沒有登記的零列只記 missing，不再多記同一原因的 mismatch。
# 處置檔一律用合成的替身（``_d3_freeze``），不碰 repo 的正式處置檔。

_DAEMONLESS_FIELDS = {"daemonless": True, "reason": "測試不啟動 daemon（合成列）", "decision_ref": "合成裁決（紅燈測試）"}
_MISSING_BB = f"daemon identity missing: {BB}"
_MISMATCH_BB = f"daemon implementation mismatch: {BB}"


def _daemonless_shapes(ctx: Ctx, label: str) -> dict[str, Any]:
    """本側 BB 案身分檔的各種形狀；``wrong`` 是另一側 bundle 的受測 daemon 量測（實作與本側宣告不同）。"""
    other = ctx.side("A" if label == "B" else "B")
    wrong = {**fs.live_row(other.bundle_dir), "role": "under_test"}
    return {
        "zero_file": (),
        "zero_absent": None,
        "correct": fs.AUTO,
        "wrong": (wrong,),
        "missing_fields": ({"role": "under_test"},),
        "auxiliary_only": ({**wrong, "role": "auxiliary"},),
    }


@pytest.mark.parametrize("registered", [True, False], ids=["registered", "unregistered"])
@pytest.mark.parametrize("label", ["A", "B"])
def test_daemonless_exempts_only_zero_identity_rows(make_ctx, label, registered):
    """N-03（ID-4）：登記 × 身分檔形狀，A、B 兩側各一。

    | 形狀 | 已登記 | 未登記 |
    |---|---|---|
    | 零列（0 位元組檔、沒有檔） | 無違規，案結果註記 ``daemonless`` | 只記 missing，不再多記 mismatch |
    | 一列正確 | 無違規，不註記 | 無違規 |
    | 一列錯誤實作／缺欄位 | 照常記 mismatch（不記 missing） | 同左 |
    | 只有 auxiliary 列 | 照常記 missing（有列，不屬零列） | 同左 |

    另一個 contract-blackbox 案（BB2）不受影響：它不登記，也不得被點名。
    """
    ctx = make_ctx(case_ids=(BB, BB2))
    if registered:
        _d3_freeze(ctx, {BB: _DAEMONLESS_FIELDS})
    zero = {"zero_file", "zero_absent"}
    expected = {
        "zero_file": ([] if registered else [_MISSING_BB]),
        "zero_absent": ([] if registered else [_MISSING_BB]),
        "correct": [],
        "wrong": [_MISMATCH_BB],
        "missing_fields": [_MISMATCH_BB],
        "auxiliary_only": [_MISSING_BB],
    }
    for round_, (shape, rows) in enumerate(_daemonless_shapes(ctx, label).items(), start=1):
        ctx.bb.set(BB, side=label, daemon_rows=rows)
        inst, result = ctx.run(label, round=round_)
        violations = [item for item in ctx.verify(label, result) if BB in item]
        assert sorted(set(violations)) == sorted(expected[shape]), (label, registered, shape, violations)
        assert not any(BB2 in item for item in ctx.verify(label, result)), (shape, ctx.verify(label, result))
        row = next(item for item in result.identity["runs"] if item["case_id"] == BB)
        assert (row.get("daemonless") is True) == (registered and shape in zero), (label, registered, shape, row)
        assert "daemonless" not in next(item for item in result.identity["runs"] if item["case_id"] == BB2)
        if registered and shape == "zero_file":
            assert result.status == "PASS", result.notes
            assert ctx.verify(label, result) == [], "已登記的零列案整側不得有任何身分違規"


@pytest.mark.parametrize("label", ["A", "B"])
def test_daemonless_registration_is_not_taken_from_run_evidence(make_ctx, label):
    """N-03：豁免只依凍結處置；run 身分列上自行帶的 ``daemonless`` 註記不算數（證據是被驗的對象，不是授權來源）。"""
    ctx = make_ctx(case_ids=(BB, BB2))
    ctx.bb.set(BB, side=label, daemon_rows=())
    _, result = ctx.run(label)
    assert ctx.verify(label, result) == [_MISSING_BB]
    for row in result.identity["runs"]:
        row["daemonless"] = True
    assert ctx.verify(label, result) == [_MISSING_BB]


def test_zero_identity_rows_do_not_double_count_with_source_build(make_ctx):
    """N-03：零列且該案受測 daemon 登記為 ``source_commit_build``（走建置目錄核對）時，同一原因也只記 missing。"""
    ctx = make_ctx(case_ids=(BB, BB2))
    _d3_freeze(ctx, {BB: {**fd.na_a_fields(),
                          "artifact_under_test": {"daemon": "source_commit_build", "cli": "release"}}})
    ctx.bb.set(BB, side="B", daemon_rows=())
    _, result = ctx.run("B")
    assert ctx.verify("B", result) == [_MISSING_BB]


def test_daemonless_frozen_row_is_loaded_through_frozen_case_list(make_ctx):
    """N-03：adapter 讀凍結處置時，以 manifest 凍結的案例清單判定 runner，所以 ``load_frozen`` 讀得到 ``daemonless``。

    反例：案例清單與凍結 SHA 不符 → 拒收（不採用任何 daemonless 登記）；沒有登記時不需要案例清單，行為不變。
    """
    disposition = importlib.import_module("tools.stage3.disposition")
    ctx = make_ctx(case_ids=(BB, BB2))
    _d3_freeze(ctx, {})  # 正式表本身有登記列；這裡改用沒有任何登記的合成表。
    without_cases = dataclasses.replace(ctx.m, case_list=None)
    plain = disposition.load_frozen(without_cases)
    assert all(row.daemonless is False for row in plain.rows.values())
    _d3_freeze(ctx, {BB: _DAEMONLESS_FIELDS})
    table = disposition.load_frozen(ctx.m)
    assert [key[2] for key, row in table.rows.items() if row.daemonless is True] == [BB]
    with pytest.raises(disposition.DispositionError):
        disposition.load_frozen(dataclasses.replace(ctx.m, case_list=None))

    cases = Path(ctx.m.repo_root) / ctx.m.case_list.path
    cases.write_bytes(cases.read_bytes() + b"\n# changed\n")
    with pytest.raises(disposition.DispositionError) as excinfo:
        disposition.load_frozen(ctx.m)
    assert "case_list" in str(excinfo.value) or "案例清單" in str(excinfo.value)


@pytest.mark.parametrize("label", ["A", "B"])
def test_daemonless_on_non_blackbox_case_makes_side_infra(make_ctx, label):
    """N-03：處置表把 ``daemonless`` 標在非 contract-blackbox 的案（bridge 的 func-test 案）→ 處置檔無效，整側 INFRA。

    不得靜默忽略該標記後照常執行：處置檔不合規屬契約錯誤。正向前提：同一份替身去掉該標記時本側 PASS。
    """
    ctx = make_ctx(case_ids=(PLAIN, BB))
    _d3_freeze(ctx, {PLAIN: _DAEMONLESS_FIELDS})
    disposition = importlib.import_module("tools.stage3.disposition")
    with pytest.raises(disposition.DispositionError) as excinfo:
        disposition.load_frozen(ctx.m)
    # 拒收原因必須是「不是 contract-blackbox 的案」，不是「未知欄位」。
    assert "contract-blackbox" in str(excinfo.value) and "未知欄位" not in str(excinfo.value), str(excinfo.value)
    inst, result = ctx.run(label)
    assert result.status == "INFRA_ERROR" and _has_note(result, "case disposition unavailable"), result.notes
    assert ctx.runner.calls == [], "處置檔無效時不得啟動任何子行程"
    _d3_freeze(ctx, {PLAIN: {"daemonless": None, "reason": None, "decision_ref": None}})
    _pass(ctx, label, round=2)
