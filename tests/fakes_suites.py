"""Task 5B suite adapter 的替身（5B-1：L1.5 func-test）。

依 plan 10 Task 5B 與 2026-12-01 編排者裁決「T5B（suite adapter）設計對照」第 11、12 項：
- 以 ``fakes_ab_diff`` 的 bridge 產生器為基礎（單向 import），再依 argv／env 改寫成 func-test 真實會寫的
  報告樹：``<report_dir>/<case_id>/bridge/<run_index>/``（run_index 自 0 起，同 func-test），以及每次呼叫的
  root ``func-test-report.json``。
- 程序退出碼與逐案證據分開控制：rc 參數只影響退出碼，不隱含產生逐案 FAIL（plan Task 5B Files 段）。
- spawn 與 terminate 的記錄包在本檔，不改 ``tests/stage3_fakes.py``。
- 不 import ``sw_core``，也不在模組層級 import ``tools.stage3.suites``（被測模組）。

本檔只寫合成資料，不啟動 func-test、daemon、bridge 或 docker。
"""

from __future__ import annotations

import hashlib
import json
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from types import MappingProxyType
from typing import Any, Callable, Iterable, Mapping, Sequence
from unittest import mock

import yaml

import fakes_ab_diff
import stage3_fakes as fakes
from stage3_fakes import FakeProc, RecordingRunner, sha256_file
from tools.stage3 import ab_manifest, dut_state
from tools.stage3.proc import CmdResult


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


class _Auto:
    """表示「依 argv／env 自動產生」的哨兵值。"""

    def __repr__(self) -> str:
        return "AUTO"


AUTO: Any = _Auto()


# ---------------------------------------------------------------- 假 repo 與 manifest


def case_rows(repo_root: Path) -> dict[str, dict[str, Any]]:
    """讀取 repo（或假 repo）的 cases.yaml，回傳 case_id → 條目。"""
    doc = yaml.safe_load((Path(repo_root) / "tests" / "acceptance" / "cases.yaml").read_text(encoding="utf-8"))
    return {row["case_id"]: row for row in doc.get("cases", []) if isinstance(row, dict) and "case_id" in row}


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


def l15_manifest(
    repo: Path,
    *,
    case_ids: Sequence[str] | None = BRIDGE_CASES,
    docker: bool = False,
    acceptance_state: str = "current",
    **overrides: Any,
) -> tuple[Path, Any]:
    """建立含 func-test 來源 YAML 的假 repo 與 L1.5 Stage 3 manifest，回傳 (路徑, AbManifest)。

    ``case_ids=None`` 保留 T1 分母鎖的完整出口集合（含 contract-blackbox，5B-1 會 fail closed）。
    """
    repo = Path(repo)
    fakes.write_fake_repo(repo, layer="l1.5", acceptance_state=acceptance_state)
    _copy_functest_sources(repo)
    _install_schemas(repo)
    values: dict[str, Any] = {}
    if case_ids is not None:
        values["case_ids"] = list(case_ids)
    if docker:
        values.update(DOCKER_OVERRIDES)
    values.update(overrides)
    path = fakes.write_ab_manifest(repo, layer="l1.5", acceptance_state=acceptance_state, **values)
    return path, ab_manifest.load_manifest(path, repo_root=repo)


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
    image_id: Any = AUTO                        # docker：預設等於 --dut-image
    stage3_context: Any = AUTO                  # AUTO：讀 SW_STAGE3_RUN_CONTEXT；None：不寫；dict：原樣寫
    release_manifest_sha256: Any = AUTO
    identity: str | None = None                 # None：用 FunctestFake 預設；"per_env"／"python_default"
    artifact_overrides: Mapping[str, Any] | None = None
    deployed: Any = AUTO                        # AUTO：量測 env CLI；Path：量測該安裝；None：刪鍵；Mapping：原樣
    deployed_patch: Callable[[dict[str, Any]], Any] | None = None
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
                })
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
        self.last = _Outcome(
            rc=-1 if timed_out_after_runs is not None else rc,
            timed_out=timed_out_after_runs is not None,
            elapsed_s=behavior.elapsed_s,
        )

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
            rows.append({"argv": [cli_path, "--socket", extra, "daemon", "status"], "rc": 0,
                         "stdout": json.dumps({"ok": True, "pid": pid, "state": "READY"}), "stderr": ""})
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


class SuitesRunner(RecordingRunner):
    """``RecordingRunner`` 加上 func-test 退出碼、docker 查詢與 spawn 記錄。"""

    def __init__(self, functest: FunctestFake | None = None,
                 script: Mapping[str, list[dict[str, Any]]] | None = None) -> None:
        super().__init__(script)
        self.functest = functest
        self.docker_rc = 0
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
    ) -> CmdResult:
        if self.functest is not None:
            self.functest.last = None
        result = super().__call__(argv, env=env, timeout=timeout, cwd=cwd, bytes_output=bytes_output)
        kind = self.calls[-1]["kind"]
        if kind == "functest" and self.functest is not None and self.functest.last is not None:
            outcome = self.functest.last
            out: Any = b"" if bytes_output else ""
            return CmdResult(rc=outcome.rc, stdout=out, stderr=out, elapsed_s=outcome.elapsed_s,
                             timed_out=outcome.timed_out)
        if kind == "docker":
            return self._docker(list(argv), bytes_output=bytes_output)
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

    def scan_by_exe(self, match_paths: Sequence[str], *, not_before: int | None) -> Any:
        self.match_paths.append(tuple(match_paths))
        return super().scan_by_exe(match_paths, not_before=not_before)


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
    _instances: dict[tuple[str, int], dut_state.Instance] = field(default_factory=dict)

    def recorded(self) -> list[dict[str, Any]]:
        return list(self.runner.calls)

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
    **manifest_overrides: Any,
) -> AbEnv:
    """建 manifest 與 ``SuitesRunner``；rc 參數只控制退出碼，``b_product_fail_rounds`` 才產生 B 側逐案 FAIL。

    5B-1 只支援 ``layer="l1.5"``。manifest_overrides 以 dotted key 傳給 ``write_ab_manifest``；
    例如 ``**{"case_ids": [...]}`` 縮小案例集合（預設為 T1 鎖的完整出口集合）。
    """
    if layer != "l1.5":
        raise NotImplementedError("5B-3")
    root = Path(root)
    repo = root / "repo"
    overrides = dict(manifest_overrides)
    case_ids = overrides.pop("case_ids", None)
    path, m = l15_manifest(repo, case_ids=case_ids, acceptance_state=acceptance_state, **overrides)
    fail_case = _product_fail_case(repo, m.case_ids)
    product_fail = {("B", int(round_)): fail_case for round_ in b_product_fail_rounds if fail_case is not None}
    functest = FunctestFake(
        repo,
        identity=functest_identity,
        rc={"A": a_functest_rc, "B": b_functest_rc},
        product_fail=product_fail,
        pids={"A": a_pid, "B": b_pid},
    )
    runner = SuitesRunner(functest)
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
    "FunctestFake",
    "PLAIN_CASE",
    "REBOOT_CASE",
    "RecordingProbe",
    "SuitesRunner",
    "ab_env",
    "case_rows",
    "cases_with_suite",
    "expected_trees",
    "l15_manifest",
    "make_instance",
    "sideloaded_install",
]
