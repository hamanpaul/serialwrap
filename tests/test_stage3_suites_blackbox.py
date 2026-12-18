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
不在本批：N1a／N1b／N3 的列（含「宣告根」「NA」「verdict-only」情境）。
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
from typing import Any

import pytest

import fakes_ab_diff
import fakes_suites as fs
import fakes_suites_blackbox as fb
from tools.stage3 import ab_manifest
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
            fb.blackbox_manifest(template, case_ids=None if ids is None else list(ids), **overrides)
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


def _diff(a_dir: Path, b_dir: Path, required: set[str]) -> dict[str, Any]:
    return diff_l15(a_dir, b_dir, registered={}, case_changes={}, required_case_ids=required,
                    rules_path=RULES_PATH)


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
        assert sorted(row["path"] for row in rows) == sorted((*SOURCE_FILES, "source/instance-roots.json"))
        for row in rows:
            assert row["sha256"] == _sha256((run / row["path"]).read_bytes()), row["path"]
        # 原始報告位元組保持原樣（adapter 不改寫 pytest 子行程寫的檔）。
        written = ctx.bb.written[("B", 1, case_id)]
        assert (run / "source" / "l1-results.json").read_bytes() == written["l1"]
        assert (run / "source" / "junit.xml").read_bytes() == written["junit"]
        assert (run / "source" / "cli-observations.ndjson").read_bytes() == written["cli"]
        assert (run / "source" / "instance-roots.json").read_bytes() == written["roots"]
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

    dirs = {}
    for label in ("A", "B"):
        inst, result = ctx.run(label)
        assert result.status == "PASS", result.notes
        assert ctx.verify(label, result) == []
        dirs[label] = inst.report_dir
        assert set(load_case_runs(inst.report_dir)) == set(required)
        for case_id in required:
            runners = {path.name for path in (inst.report_dir / case_id).iterdir() if path.is_dir()}
            assert runners == {runner_of[case_id]}, (label, case_id, runners)
        assert {row["case_id"] for row in result.identity["runs"]} == set(required)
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
