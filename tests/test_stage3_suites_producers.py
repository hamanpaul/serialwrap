# tests/test_stage3_suites_producers.py
"""P9-T5B 子 PR 5B-1：func-test 產生端承接凍結 context（R3-01，2026-12-01 裁決第 5 項）。

- 設 ``SW_STAGE3_RUN_CONTEXT``（凍結 context 檔的路徑）時，func-test 在選案前讀取並驗證；每個 run 的
  ``manifest.json`` 與 root ``func-test-report.json`` 都記
  ``stage3_context: {"sha256": <檔案原位元組 SHA256>, "context": <七個欄位>}``，manifest 須通過
  ``tests/acceptance/l15_manifest.schema.json``。
- 檔案不可讀、多欄或缺欄 → 退出碼 2，不執行任何案例，不寫任何案例目錄或 root 報告。
- 未設 env → 行為與現行相同：不讀 context，報告不含 ``stage3_context``，選出的案例集合不變；輸出除 ``stage3_context`` 與易變欄位外與設 env 時逐欄相同（``test_functest_without_run_context_is_unchanged``）。

本檔以函式層在行程內呼叫 ``func-test/runner.py`` 的 ``main``：以替身取代 ``TestRunner.run``，只呼叫真實的
``_write_manifest``；git、平台查詢與子程序一律替換，不啟動 daemon、bridge 或 docker。
"""
from __future__ import annotations

import hashlib
import json
import os
import sys
from datetime import datetime, timezone
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parents[1]
FUNC_TEST_DIR = REPO_ROOT / "func-test"
if str(FUNC_TEST_DIR) not in sys.path:
    sys.path.insert(0, str(FUNC_TEST_DIR))

CONTEXT_ENV = "SW_STAGE3_RUN_CONTEXT"
CASE = "co-01-line-buffering"
CONTEXT = {
    "candidate_round_id": "0" * 31 + "1",
    "rc_tag": "v1.0.0-rc.1",
    "platform": "linux",
    "archive_sha256": "a" * 64,
    "artifact_id": "b" * 64,
    "required_cases_sha256": "c" * 64,
    "run_id": "test-l1-5-linux",
}
_DEPLOYED = {
    "schema_version": "deployed-content.v1",
    "measured_at": "2026-12-01T00:00:00+00:00",
    "cli_configured": "fixture-cli",
    "cli_resolved": "fixture-cli",
    "cli_sha256": None,
    "install_dir": None,
    "release_manifest_sha256": None,
    "bundle_tree_sha256": None,
    "runtime_tree_sha256": None,
    "entry_dir_sha256": None,
    "daemon_configured": None,
    "daemon_resolved": None,
    "daemon_sha256": None,
    "error": "unresolved",
}


def _fail_subprocess(*args: Any, **kwargs: Any) -> Any:
    raise AssertionError(f"本測試不得啟動子程序：{args!r}")


@pytest.fixture
def runner_module(monkeypatch: pytest.MonkeyPatch, tmp_path: Path):
    import runner
    import uart_stdio_bridge.evidence.manifest as evidence_manifest

    cli = tmp_path / "bin" / "serialwrap"
    daemon = tmp_path / "bin" / "serialwrapd"
    cli.parent.mkdir()
    cli.write_text("# fixture cli\n", encoding="utf-8")
    daemon.write_text("# fixture daemon\n", encoding="utf-8")
    monkeypatch.setenv("SERIALWRAP_CLI_EXE", str(cli))
    monkeypatch.setenv("SERIALWRAP_DAEMON_EXE", str(daemon))
    monkeypatch.delenv(CONTEXT_ENV, raising=False)
    monkeypatch.setattr(runner.subprocess, "run", _fail_subprocess)
    monkeypatch.setattr(runner.subprocess, "Popen", _fail_subprocess)
    monkeypatch.setattr(runner.TestRunner, "_git_value", staticmethod(lambda *args: None))
    monkeypatch.setattr(runner.TestRunner, "_acceptance_cases_info", lambda self: (None, False))
    monkeypatch.setattr(evidence_manifest, "platform_info", lambda **kwargs: {
        "os": "fixture", "release": "fixture", "version": "fixture", "machine": "fixture", "python": "3",
        "evidence_insufficient": [],
    })
    artifacts = {
        "cli": {"path": str(cli), "sha256": "1" * 64, "version_stdout": "serialwrap 1.0.0\n"},
        "daemon": {"argv": [str(daemon)], "sha256": "2" * 64, "implementation": "rust",
                   "package_tree_sha256": None, "repo_tree_sha256": None},
        "release_manifest_sha256": "3" * 64,
    }
    seen: list[str] = []
    outcome = {"verdict": "PASS"}

    def fake_run(self: Any) -> tuple[bool, str]:
        seen.append(self.tc.name)
        self._deployed_start = dict(_DEPLOYED)
        self._deployed_end = dict(_DEPLOYED)
        self._bridge_tool = {"name": "fixture", "version": "1", "tree_sha256": "6" * 64, "approved": True}
        self._write_manifest(artifacts, None)
        verdict = outcome["verdict"]
        self.last_result = self._result(verdict, "fixture")
        return verdict == "PASS", "fixture"

    monkeypatch.setattr(runner.TestRunner, "run", fake_run)
    runner._fixture_outcome = outcome
    return runner, seen


def _argv(tmp_path: Path, out: Path, *, list_only: bool = False) -> list[str]:
    selftest = tmp_path / "selftest.json"
    selftest.write_text("{}\n", encoding="utf-8")
    argv = ["--mode", "bridge", "--selftest-report", str(selftest), "--case", CASE, "--report-dir", str(out),
            # Windows bridge 的必填參數；POSIX 上只是原樣傳給 TestRunner（本測試以替身取代 run）。
            "--daemon-com", "COM90", "--bridge-com", "COM91", "--transport-mode", "virtual_com0com"]
    if list_only:
        argv.append("--list")
    return argv


def _manifests(out: Path) -> list[dict[str, Any]]:
    return [json.loads(path.read_text(encoding="utf-8")) for path in sorted(out.glob("*/bridge/*/manifest.json"))]


def _validate_manifest(manifest: dict[str, Any]) -> None:
    jsonschema = pytest.importorskip("jsonschema")
    schema = json.loads((REPO_ROOT / "tests" / "acceptance" / "l15_manifest.schema.json").read_text(encoding="utf-8"))
    jsonschema.Draft202012Validator(schema).validate(manifest)


def _write_context(path: Path, value: Any) -> bytes:
    raw = (json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode("utf-8")
    path.write_bytes(raw)
    return raw


def test_functest_run_context_recorded(runner_module, tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    runner, seen = runner_module

    # 未設 env：與現行相同，不寫 stage3_context，manifest 通過現行 schema。
    plain_out = tmp_path / "plain"
    assert runner.main(_argv(tmp_path, plain_out)) == 0
    plain_seen = list(seen)
    plain_report = json.loads((plain_out / "func-test-report.json").read_text(encoding="utf-8"))
    assert "stage3_context" not in plain_report
    manifests = _manifests(plain_out)
    assert manifests and all("stage3_context" not in manifest for manifest in manifests)
    for manifest in manifests:
        _validate_manifest(manifest)

    # 設 env：每個 run 的 manifest 與 root 報告都記同一份 context，SHA 為檔案原位元組。
    context_path = tmp_path / "run-context.json"
    raw = _write_context(context_path, CONTEXT)
    expected = {"sha256": hashlib.sha256(raw).hexdigest(), "context": CONTEXT}
    monkeypatch.setenv(CONTEXT_ENV, str(context_path))
    seen.clear()
    out = tmp_path / "with-context"
    assert runner.main(_argv(tmp_path, out)) == 0
    assert seen == plain_seen, "設定 context 不得改變選出的案例集合"
    report = json.loads((out / "func-test-report.json").read_text(encoding="utf-8"))
    assert report.get("stage3_context") == expected
    manifests = _manifests(out)
    assert manifests
    for manifest in manifests:
        assert manifest.get("stage3_context") == expected
        _validate_manifest(manifest)


@pytest.mark.parametrize("kind", ["missing-file", "directory", "extra-field", "missing-field", "empty-value"])
def test_functest_run_context_recorded_invalid_context_exits_2(runner_module, tmp_path: Path,
                                                               monkeypatch: pytest.MonkeyPatch, kind: str):
    runner, seen = runner_module
    context_path = tmp_path / "run-context.json"
    if kind == "directory":
        context_path.mkdir()
    elif kind == "extra-field":
        _write_context(context_path, {**CONTEXT, "extra": "x"})
    elif kind == "missing-field":
        _write_context(context_path, {key: value for key, value in CONTEXT.items() if key != "run_id"})
    elif kind == "empty-value":
        _write_context(context_path, {**CONTEXT, "rc_tag": ""})
    monkeypatch.setenv(CONTEXT_ENV, str(context_path))

    out = tmp_path / "out"
    assert runner.main(_argv(tmp_path, out)) == 2
    assert seen == []
    assert not out.exists() or list(out.iterdir()) == []

    listed = tmp_path / "listed"
    assert runner.main(_argv(tmp_path, listed, list_only=True)) == 2
    assert not listed.exists() or list(listed.iterdir()) == []


# 2026-12-01 編排者：5B-1 適用 Stage 3 放行的條件之一，是以測試鎖住 func-test 未設 env 時行為不變。
_VOLATILE_KEYS = frozenset({"started_at", "created_at", "run_id", "evidence_dir"})


def _normalized(value: Any) -> Any:
    """移除 stage3_context，並把每次執行都不同的時間戳、run_id 與證據路徑換成固定記號。"""
    if isinstance(value, dict):
        return {
            key: ("<volatile>" if key in _VOLATILE_KEYS else _normalized(item))
            for key, item in value.items()
            if key != "stage3_context"
        }
    if isinstance(value, list):
        return [_normalized(item) for item in value]
    return value


def _outputs(out: Path) -> dict[str, Any]:
    return {
        "tree": sorted(path.relative_to(out).as_posix() for path in out.rglob("*")),
        "report": _normalized(json.loads((out / "func-test-report.json").read_text(encoding="utf-8"))),
        "manifests": [_normalized(manifest) for manifest in _manifests(out)],
    }


def _stdout_lines(text: str, out: Path) -> list[str]:
    return [line.replace(str(out), "<out>") for line in text.splitlines()]


def test_functest_without_run_context_is_unchanged(runner_module, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
                                                   capsys: pytest.CaptureFixture[str]):
    """未設 env 時維持舊路徑；以固定結果驗證選案、輸出及退出碼。"""
    import tools.stage3.candidate_context as candidate_context

    runner, seen = runner_module
    real_loader = candidate_context.load_run_context_bytes
    real_init = runner.TestRunner.__init__
    real_write_summary = runner._write_summary_report
    unset_init_contexts: list[Any] = []
    unset_report_contexts: list[Any] = []

    def spy_init(self: Any, *args: Any, **kwargs: Any) -> None:
        if CONTEXT_ENV not in os.environ:
            unset_init_contexts.append(kwargs.get("stage3_context", "<omitted>"))
        real_init(self, *args, **kwargs)

    def spy_write_summary(*args: Any, **kwargs: Any) -> Any:
        if CONTEXT_ENV not in os.environ:
            unset_report_contexts.append(kwargs.get("stage3_context", "<omitted>"))
        return real_write_summary(*args, **kwargs)

    monkeypatch.setattr(runner.TestRunner, "__init__", spy_init)
    monkeypatch.setattr(runner, "_write_summary_report", spy_write_summary)

    def must_not_load(raw: bytes) -> Any:
        raise AssertionError("未設 SW_STAGE3_RUN_CONTEXT 時不得讀取 run context")

    monkeypatch.setattr(candidate_context, "load_run_context_bytes", must_not_load)
    assert CONTEXT_ENV not in os.environ

    plain_out = tmp_path / "plain"
    assert runner.main(_argv(tmp_path, plain_out)) == 0
    plain_stdout = _stdout_lines(capsys.readouterr().out, plain_out)
    plain_seen = list(seen)
    plain = _outputs(plain_out)
    assert "stage3_context" not in json.loads((plain_out / "func-test-report.json").read_text(encoding="utf-8"))
    assert all("stage3_context" not in manifest for manifest in _manifests(plain_out))
    assert unset_init_contexts == [None]
    assert unset_report_contexts == [None, None]

    listed_plain = tmp_path / "listed-plain"
    assert runner.main(_argv(tmp_path, listed_plain, list_only=True)) == 0
    listed_plain_stdout = _stdout_lines(capsys.readouterr().out, listed_plain)

    monkeypatch.setattr(candidate_context, "load_run_context_bytes", real_loader)
    context_path = tmp_path / "run-context.json"
    _write_context(context_path, CONTEXT)
    monkeypatch.setenv(CONTEXT_ENV, str(context_path))
    seen.clear()
    context_out = tmp_path / "with-context"
    assert runner.main(_argv(tmp_path, context_out)) == 0
    context_stdout = _stdout_lines(capsys.readouterr().out, context_out)
    assert seen == plain_seen
    assert _outputs(context_out) == plain
    assert context_stdout == plain_stdout

    listed_context = tmp_path / "listed-context"
    assert runner.main(_argv(tmp_path, listed_context, list_only=True)) == 0
    assert _stdout_lines(capsys.readouterr().out, listed_context) == listed_plain_stdout


@pytest.mark.parametrize("verdict, expected_rc", [("PASS", 0), ("FAIL", 1), ("SKIP", 1)])
def test_functest_without_run_context_keeps_result_exit_and_reports(runner_module, tmp_path: Path,
                                                                   monkeypatch: pytest.MonkeyPatch,
                                                                   verdict: str, expected_rc: int):
    runner, _seen = runner_module
    runner._fixture_outcome["verdict"] = verdict
    context_path = tmp_path / "run-context.json"
    _write_context(context_path, CONTEXT)

    monkeypatch.delenv(CONTEXT_ENV, raising=False)
    without_context = tmp_path / f"without-{verdict.lower()}"
    no_env_rc = runner.main(_argv(tmp_path, without_context))
    no_env_outputs = _outputs(without_context)

    monkeypatch.setenv(CONTEXT_ENV, str(context_path))
    with_context = tmp_path / f"with-{verdict.lower()}"
    with_env_rc = runner.main(_argv(tmp_path, with_context))
    with_env_outputs = _outputs(with_context)

    assert no_env_rc == with_env_rc == expected_rc
    assert no_env_outputs == with_env_outputs
    assert no_env_rc == (0 if verdict == "PASS" else 1)


def test_functest_context_none_is_byte_identical_to_omitted(runner_module, tmp_path: Path,
                                                            monkeypatch: pytest.MonkeyPatch):
    runner, _seen = runner_module

    class FixedDateTime:
        @classmethod
        def now(cls, tz: Any = None) -> datetime:
            return datetime(2026, 12, 1, tzinfo=timezone.utc)

    monkeypatch.setattr(runner, "datetime", FixedDateTime)
    results = [{"case_id": CASE, "mode": "bridge", "verdict": "PASS"}]
    report_none = runner._write_summary_report(
        tmp_path / "summary-none", results, started_at="fixed", complete=True, stage3_context=None,
    )
    report_omitted = runner._write_summary_report(
        tmp_path / "summary-omitted", results, started_at="fixed", complete=True,
    )
    assert report_none.read_bytes() == report_omitted.read_bytes()

    tc = runner.discover_test_cases(runner.FUNC_TEST_DIR / "cases", case_name=CASE)[0]
    artifacts = {
        "cli": {"path": str(os.environ["SERIALWRAP_CLI_EXE"]), "sha256": "1" * 64,
                "version_stdout": "serialwrap 1.0.0\n"},
        "daemon": {"argv": [os.environ["SERIALWRAP_DAEMON_EXE"]], "sha256": "2" * 64,
                    "implementation": "rust", "package_tree_sha256": None, "repo_tree_sha256": None},
        "release_manifest_sha256": "3" * 64,
    }

    def write_manifest(path: Path, *, pass_none: bool) -> bytes:
        kwargs = {"tc": tc, "mode": "bridge", "report_dir": path, "run_index": 0}
        if pass_none:
            kwargs["stage3_context"] = None
        test_runner = runner.TestRunner(**kwargs)
        test_runner._deployed_start = dict(_DEPLOYED)
        test_runner._deployed_end = dict(_DEPLOYED)
        test_runner._bridge_tool = {"name": "fixture", "version": "1", "tree_sha256": "6" * 64,
                                    "approved": True}
        test_runner._write_manifest(artifacts, None)
        return test_runner.run_dir.joinpath("manifest.json").read_bytes()

    monkeypatch.setattr(runner.uuid, "uuid4", lambda: SimpleNamespace(hex="fixed-run-id"))
    explicit_none = write_manifest(tmp_path / "manifest-none", pass_none=True)
    omitted = write_manifest(tmp_path / "manifest-omitted", pass_none=False)
    assert explicit_none == omitted
    manifest = json.loads(explicit_none)
    assert "stage3_context" not in manifest


def test_l15_manifest_schema_rejects_trailing_newlines(runner_module, tmp_path: Path,
                                                       monkeypatch: pytest.MonkeyPatch):
    jsonschema = pytest.importorskip("jsonschema")
    from tools.stage3.candidate_context import load_run_context_bytes

    runner, _seen = runner_module
    context_path = tmp_path / "run-context.json"
    raw = _write_context(context_path, CONTEXT)
    monkeypatch.setenv(CONTEXT_ENV, str(context_path))
    out = tmp_path / "schema-manifest"
    assert runner.main(_argv(tmp_path, out)) == 0
    manifest = _manifests(out)[0]
    schema = json.loads((REPO_ROOT / "tests" / "acceptance" / "l15_manifest.schema.json").read_text(encoding="utf-8"))
    validator = jsonschema.Draft202012Validator(schema)

    load_run_context_bytes(raw)
    validator.validate(manifest)
    for field, value in CONTEXT.items():
        malformed = {**CONTEXT, field: value + "\n"}
        malformed_raw = (json.dumps(malformed, sort_keys=True) + "\n").encode("utf-8")
        with pytest.raises(ValueError):
            load_run_context_bytes(malformed_raw)
        altered = json.loads(json.dumps(manifest))
        altered["stage3_context"]["context"][field] = malformed[field]
        assert not validator.is_valid(altered), field

    altered_sha = json.loads(json.dumps(manifest))
    altered_sha["stage3_context"]["sha256"] += "\n"
    assert not validator.is_valid(altered_sha), "stage3_context.sha256"
