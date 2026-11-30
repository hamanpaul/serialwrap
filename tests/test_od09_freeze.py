"""OD-09 凍結與候選長跑登記的契約失敗測試。"""

from __future__ import annotations

import ast
import copy
import hashlib
import json
import os
import re
import shlex
import subprocess
import sys
import threading
import textwrap
import time
from dataclasses import asdict, replace
from pathlib import Path

import pytest

import fakes_od09


ROOT = Path(__file__).resolve().parents[1]
pytestmark = [pytest.mark.core_portable]

_LEGACY_CANDIDATE_HISTORY_SHA256 = "f178b18eb6be3deb69e473fa4aa9887451ad6eefbd3d9835eaf7da22011e5fc5"
_EXPECTED_CANDIDATE_LONGRUN_ITEMS = {
    "S1B-L3-MIXED-48H-WINDOWS": "windows",
    "S24-L3-LRMIXED-48H-LINUX": "linux",
    "S24-L3-LRMIXED-48H-WINDOWS": "windows",
}
_OD09_TEMPLATE_FACTORY = None


@pytest.fixture(scope="module", autouse=True)
def _prepare_od09_env_template(tmp_path_factory):
    """先建一份唯讀基底；每個測試仍使用自己的完整檔案副本。"""
    global _OD09_TEMPLATE_FACTORY

    _OD09_TEMPLATE_FACTORY = tmp_path_factory
    fakes_od09.od09_env_template(tmp_path_factory)


def _od09():
    from realhw.acceptance import od09_freeze

    return od09_freeze


def _gate():
    from realhw.acceptance import gate

    return gate


def _yaml():
    import yaml

    return yaml


def _load_yaml(path: Path):
    return _yaml().safe_load(path.read_text(encoding="utf-8"))


def _write_yaml(path: Path, value) -> None:
    path.write_text(_yaml().safe_dump(value, sort_keys=False, allow_unicode=True), encoding="utf-8")


def _read_json(path: Path):
    return json.loads(path.read_text(encoding="utf-8"))


def _write_json(path: Path, value) -> None:
    path.write_text(json.dumps(value, ensure_ascii=False, sort_keys=True), encoding="utf-8")


def _proposal_digest(proposal: dict) -> str:
    value = {key: item for key, item in proposal.items() if key != "proposal_sha256"}
    encoded = json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def _keys(value):
    if isinstance(value, dict):
        for key, item in value.items():
            yield key
            yield from _keys(item)
    elif isinstance(value, list):
        for item in value:
            yield from _keys(item)


def _refresh_index_item(env, item_id: str) -> None:
    index = _load_yaml(env.stage0_index)
    item = next(item for item in index["items"] if item["id"] == item_id)
    artifact = env.evidence_root / item["artifact_path"]
    item["sha256"] = hashlib.sha256(artifact.read_bytes()).hexdigest()
    _write_yaml(env.stage0_index, index)


def _sync_baseline_references(env, proposal: dict) -> None:
    current_sha = hashlib.sha256(env.acceptance.read_bytes()).hexdigest()
    for platform, gate_path in env.baseline_gates.items():
        gate_value = _read_json(gate_path)
        gate_value["acceptance"]["sha256"] = current_sha
        _write_json(gate_path, gate_value)
        item_id = _od09().BASELINE_ITEMS[platform]
        _refresh_index_item(env, item_id)
        proposal["baseline_artifacts"][platform]["release_gate_sha256"] = hashlib.sha256(
            gate_path.read_bytes()
        ).hexdigest()
    proposal["proposal_sha256"] = _proposal_digest(proposal)


def _new_env(tmp_path: Path, **kwargs):
    template_root, template_env = fakes_od09.od09_env_template(_OD09_TEMPLATE_FACTORY, **kwargs)
    return fakes_od09.clone_od09_env(template_root, template_env, tmp_path)


def _candidate_history_bytes() -> bytes:
    """讀取 OD-109 前既有的完整候選開跑歷史，不在測試中重建或改寫它。"""
    path = ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson"
    raw = path.read_bytes()
    assert hashlib.sha256(raw).hexdigest() == _LEGACY_CANDIDATE_HISTORY_SHA256
    assert raw.endswith(b"\n")
    return raw


def _seed_candidate_history(env) -> bytes:
    """在隔離帳本前置完整歷史，模擬以原歷史為前綴建立的追加帳本。"""
    history = _candidate_history_bytes()
    env.ledger.write_bytes(history)
    return history


def _candidate_history_anchor_kwargs() -> dict[str, object]:
    """回傳已核對的 OD-109 歷史錨點，供相容介面測試明確傳入。"""
    history = _candidate_history_bytes()
    records = len([line for line in history.split(b"\n") if line.strip()])
    return {"history_sha256": hashlib.sha256(history).hexdigest(), "history_records": records}


def _seed_checkpointed_candidate_history(env, checkpoint: Path) -> bytes:
    """建立完整 OD-109 歷史與涵蓋全文的檢查點。"""
    history = _seed_candidate_history(env)
    checkpoint.write_bytes(_checkpoint_bytes_for(env.ledger, history))
    return history


def _seed_checkpointed_history_at(ledger: Path, checkpoint: Path) -> bytes:
    """在指定隔離路徑建立完整 OD-109 歷史與檢查點。"""
    history = _candidate_history_bytes()
    ledger.write_bytes(history)
    checkpoint.write_bytes(_checkpoint_bytes_for(ledger, history))
    return history


def _checkpoint_kwargs(checkpoint: dict[str, object]) -> dict[str, object]:
    """把 registration 回傳的完整帳本檢查點轉成下一次呼叫的引數。"""
    return {"history_sha256": checkpoint["sha256"], "history_records": checkpoint["records"]}


def _checkpoint_bytes_for(ledger: Path, raw: bytes) -> bytes:
    return (
        json.dumps(
            {
                "format_version": 1,
                "ledger_path": str(ledger.resolve()),
                "sha256": hashlib.sha256(raw).hexdigest(),
                "records": len([line for line in raw.split(b"\n") if line.strip()]),
            },
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
        + b"\n"
    )


def _flat_directory_bytes(directory: Path) -> dict[str, bytes]:
    return {path.name: path.read_bytes() for path in directory.iterdir() if path.is_file()}


def _empty_ledger_checkpoint_kwargs() -> dict[str, object]:
    return {"history_sha256": hashlib.sha256(b"").hexdigest(), "history_records": 0}


def _run_od09_cli(*args: str | Path) -> subprocess.CompletedProcess[str]:
    import os

    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (os.pathsep + existing_pythonpath if existing_pythonpath else "")
    return subprocess.run(
        [sys.executable, "-m", "realhw.acceptance.od09_freeze", *(str(arg) for arg in args)],
        cwd=ROOT,
        env=child_env,
        capture_output=True,
        text=True,
        check=False,
        timeout=60,
    )


def _cli_json(result: subprocess.CompletedProcess[str]) -> dict:
    return json.loads(result.stdout.strip().splitlines()[-1])


def _run_concurrent_candidate_cli(
    tmp_path: Path,
    call_specs: list[tuple[list[str | Path], Path]],
) -> list[subprocess.CompletedProcess[str]]:
    """以就緒／放行檔同步 CLI 子程序，並在讀帳本後協調兩個呼叫的重疊點。"""
    import os
    import time

    go = tmp_path / "cli-go"
    read_barrier = tmp_path / "ledger-read-barrier"
    read_barrier.mkdir()
    script = textwrap.dedent("""
        import sys
        import time
        from pathlib import Path
        from realhw.acceptance import od09_freeze

        ready = Path(sys.argv[1])
        go = Path(sys.argv[2])
        process_id = sys.argv[3]
        barrier = Path(sys.argv[4])
        original_read = od09_freeze.read_candidate_ledger

        def synchronized_read(*args, **kwargs):
            rows = original_read(*args, **kwargs)
            (barrier / ("read-" + process_id)).write_bytes(b"read")
            deadline = time.monotonic() + 2.0
            while not all((barrier / ("read-" + other)).exists() for other in ("0", "1")):
                if time.monotonic() >= deadline:
                    break
                time.sleep(0.01)
            return rows

        od09_freeze.read_candidate_ledger = synchronized_read
        ready.write_bytes(b"ready")
        while not go.exists():
            time.sleep(0.01)
        sys.exit(od09_freeze.main(sys.argv[5:]))
    """)
    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (os.pathsep + existing_pythonpath if existing_pythonpath else "")
    processes = [
        subprocess.Popen(
            [
                sys.executable,
                "-c",
                script,
                str(tmp_path / f"cli-ready-{index}"),
                str(go),
                str(index),
                str(read_barrier),
                *(str(argument) for argument in arguments),
            ],
            cwd=cwd,
            env=child_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        for index, (arguments, cwd) in enumerate(call_specs)
    ]
    deadline = time.monotonic() + 120
    try:
        while not all((tmp_path / f"cli-ready-{index}").exists() for index in range(len(processes))):
            if time.monotonic() >= deadline:
                raise AssertionError("CLI 子程序未完成併發測試屏障準備")
            exited = [process for process in processes if process.poll() is not None]
            if exited:
                raise AssertionError("CLI 子程序在放行屏障前提前結束")
            time.sleep(0.01)
        go.write_bytes(b"go")
        results = []
        for process in processes:
            stdout, stderr = process.communicate(timeout=120)
            results.append(subprocess.CompletedProcess(process.args, process.returncode, stdout, stderr))
        return results
    finally:
        for process in processes:
            if process.poll() is None:
                process.kill()
                process.communicate()


def _candidate_cli_args(
    acceptance: Path,
    ledger: str | Path,
    checkpoint: Path,
    *,
    run_id: str = "same-r3-run-id",
) -> list[str | Path]:
    return [
        "register-candidate",
        "--acceptance", acceptance,
        "--item", "S1B-L3-MIXED-48H-WINDOWS",
        "--platform", "windows",
        "--run-id", run_id,
        "--started-at", "2026-11-22T12:34:56+00:00",
        "--ledger", ledger,
        "--checkpoint-file", checkpoint,
    ]


def _replace_wrapper_script() -> str:
    """回傳暫存子程序 wrapper，記錄每次真實 os.replace 的成功或例外。"""
    return textwrap.dedent("""
        import json
        import os
        import sys
        import time
        from pathlib import Path
        from realhw.acceptance import od09_freeze

        conflict_marker = Path(sys.argv[1])
        event_log = Path(sys.argv[2])
        cli_args = sys.argv[3:]
        original_replace = os.replace
        attempts = 0

        def atomic_write(path, raw):
            temporary = path.with_name(path.name + ".tmp")
            with temporary.open("xb") as stream:
                stream.write(raw)
                stream.flush()
                os.fsync(stream.fileno())
            os.rename(temporary, path)

        def record(event):
            with event_log.open("ab") as stream:
                stream.write(json.dumps(event, sort_keys=True, separators=(",", ":")).encode("utf-8") + b"\\n")
                stream.flush()
                os.fsync(stream.fileno())

        def observed_replace(source, target):
            global attempts
            attempts += 1
            try:
                result = original_replace(source, target)
            except BaseException as exc:
                winerror = getattr(exc, "winerror", None)
                record({
                    "attempt": attempts,
                    "outcome": "error",
                    "error_type": type(exc).__name__,
                    "winerror": winerror,
                    "message": str(exc),
                })
                if (isinstance(exc, PermissionError) and winerror in (5, 32)
                        and not conflict_marker.exists()):
                    marker = json.dumps(
                        {"winerror": winerror, "attempt": attempts},
                        sort_keys=True,
                        separators=(",", ":"),
                    ).encode("utf-8") + b"\\n"
                    atomic_write(conflict_marker, marker)
                raise
            else:
                record({"attempt": attempts, "outcome": "success", "result": "returned"})
                return result

        od09_freeze.os.replace = observed_replace
        sys.exit(od09_freeze.main(cli_args))
    """)


def _spawn_wrapped_registration(
    tmp_path: Path,
    *,
    name: str,
    conflict_marker: Path,
    event_log: Path,
    acceptance: Path,
    ledger: Path,
    checkpoint: Path,
    run_id: str,
) -> subprocess.Popen[str]:
    script_path = tmp_path / f"{name}-replace-wrapper.py"
    script_path.write_bytes(_replace_wrapper_script().encode("utf-8"))
    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (
        os.pathsep + existing_pythonpath if existing_pythonpath else ""
    )
    return subprocess.Popen(
        [
            sys.executable,
            str(script_path),
            str(conflict_marker),
            str(event_log),
            *(str(argument) for argument in _candidate_cli_args(
                acceptance, ledger, checkpoint, run_id=run_id
            )),
        ],
        cwd=ROOT,
        env=child_env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )


def _wait_for_marker_or_exit(
    marker: Path,
    process: subprocess.Popen[str],
    *,
    timeout_s: float = 120,
) -> str:
    deadline = time.monotonic() + timeout_s
    while True:
        if marker.exists():
            return "marker"
        if process.poll() is not None:
            return "exit"
        if time.monotonic() >= deadline:
            raise AssertionError(f"等待檔案或子程序結束逾時：{marker.name}")
        time.sleep(0.01)


def _read_replace_events(event_log: Path) -> list[dict[str, object]]:
    if not event_log.exists():
        return []
    return [json.loads(line) for line in event_log.read_text(encoding="utf-8").splitlines()]


def _assert_replace_wrapper_platform_result(
    conflict_marker: Path,
    events: list[dict[str, object]],
) -> None:
    assert events, "replace wrapper 未攔截到 os.replace 呼叫"
    assert all(isinstance(event.get("attempt"), int) for event in events)
    if os.name == "nt":
        assert conflict_marker.is_file(), "Windows 未觀察到真實替換衝突"
        marker = json.loads(conflict_marker.read_text(encoding="utf-8"))
        conflicts = [
            event for event in events
            if event.get("outcome") == "error"
            and event.get("error_type") == "PermissionError"
            and event.get("winerror") in (5, 32)
        ]
        assert conflicts
        assert marker["winerror"] in (5, 32)
        assert marker["attempt"] == conflicts[0]["attempt"]
        assert any(
            event.get("outcome") == "success"
            and event["attempt"] > marker["attempt"]
            for event in events
        ), "真實衝突後沒有觀察到成功替換"
    else:
        assert not conflict_marker.exists(), "POSIX 替換開啟中的檔案不應產生 sharing violation"
        assert any(event.get("outcome") == "success" for event in events)


def _assert_single_candidate_registration(
    results: list[subprocess.CompletedProcess[str]],
    *,
    ledger: Path,
    checkpoint: Path,
    history: bytes,
) -> None:
    successes = [result for result in results if result.returncode == 0]
    failures = [result for result in results if result.returncode != 0]
    assert len(successes) == 1
    assert len(failures) == 1
    assert "run_id 已登記" in failures[0].stderr
    response_checkpoint = _cli_json(successes[0])["ledger_checkpoint"]
    ledger_bytes = ledger.read_bytes()
    checkpoint_doc = json.loads(checkpoint.read_bytes())
    rows = [json.loads(line) for line in ledger_bytes.splitlines() if line]
    assert ledger_bytes.startswith(history)
    assert len(rows) == 3
    assert [row["run_id"] for row in rows].count("same-r3-run-id") == 1
    assert response_checkpoint == {
        "sha256": hashlib.sha256(ledger_bytes).hexdigest(),
        "records": len(rows),
    }
    assert checkpoint_doc["ledger_path"] == str(ledger.resolve())
    assert checkpoint_doc["sha256"] == response_checkpoint["sha256"]
    assert checkpoint_doc["records"] == response_checkpoint["records"]


def _make_proposal(env):
    od09 = _od09()
    return od09.propose(env.linux_stats, env.windows_stats, baseline_gates=env.baseline_gates,
                        generated_at=fakes_od09.ts(20, 8))


def _freeze(env, *, overrides=None, now=None, proposal=None):
    od09 = _od09()
    proposal = proposal or _make_proposal(env)
    report = od09.freeze(
        env.acceptance,
        proposal,
        decision_id="OD-09-F1",
        approved_by="owner",
        overrides=overrides or {},
        stage0_index=env.stage0_index,
        evidence_root=env.evidence_root,
        ledger_path=env.ledger,
        addenda_path=env.addenda,
        now=now or fakes_od09.ts(20, 9),
    )
    return report, proposal


def _assert_freeze_invalid(env, proposal, *, detail_path: str | None = None):
    od09 = _od09()
    acceptance_before = env.acceptance.read_bytes()
    addenda_before = env.addenda.read_bytes()
    with pytest.raises(od09.Od09Error) as error:
        od09.freeze(
            env.acceptance,
            proposal,
            decision_id="OD-09-F1",
            approved_by="owner",
            overrides={},
            stage0_index=env.stage0_index,
            evidence_root=env.evidence_root,
            ledger_path=env.ledger,
            addenda_path=env.addenda,
            now=fakes_od09.ts(20, 9),
        )
    assert error.value.code == "HARNESS_OD09_BASELINE_INVALID"
    if detail_path is not None:
        assert any(detail_path in item for item in error.value.detail)
    assert env.acceptance.read_bytes() == acceptance_before
    assert env.addenda.read_bytes() == addenda_before


@pytest.mark.process_rpc
def test_stage0_chain_without_later_phases(tmp_path):
    """R4-F2：端到端鏈只使用 P2 交付物。"""
    script = textwrap.dedent(f"""
        import hashlib, importlib.abc, json, sys
        BLOCKED = ("tools.stage3", "sw_core")
        class _Block(importlib.abc.MetaPathFinder):
            def find_spec(self, name, path=None, target=None):
                if name.startswith(BLOCKED):
                    raise ImportError("later-phase module imported: " + name)
                return None
        sys.path.insert(0, {str(ROOT)!r}); sys.path.insert(0, {str(ROOT / "tests")!r})
        sys.meta_path.insert(0, _Block())
        from pathlib import Path
        import fakes_od09
        from realhw.acceptance import gate, od09_freeze
        env = fakes_od09.od09_env(Path({str(tmp_path)!r}))
        assert not (env.repo / "tests" / "acceptance" / "stage_exits.json").exists()
        assert not (env.repo / "docs" / "rust-refactor" / "evidence" / "index.json").exists()
        prop = od09_freeze.propose(env.linux_stats, env.windows_stats, baseline_gates=env.baseline_gates,
                                   generated_at=fakes_od09.ts(20, 8))
        od09_freeze.freeze(env.acceptance, prop, decision_id="OD-09-F1", approved_by="owner", overrides={{}},
                           stage0_index=env.stage0_index, evidence_root=env.evidence_root, ledger_path=env.ledger,
                           addenda_path=env.addenda, now=fakes_od09.ts(20, 9))
        history = (Path({str(ROOT)!r}) / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson").read_bytes()
        env.ledger.write_bytes(history)
        od09_freeze.register_candidate_start(env.acceptance, item_id="S1B-L3-MIXED-48H-WINDOWS", platform="windows",
                                             run_id="s1b-1", started_at=fakes_od09.ts(21, 0), ledger_path=env.ledger,
                                             history_sha256=hashlib.sha256(history).hexdigest(),
                                             history_records=len([line for line in history.split(b"\\n") if line.strip()]))
        run = fakes_od09.longrun_case(Path({str(tmp_path)!r}) / "cand", platform="windows", started_at=fakes_od09.ts(21, 0))
        baseline = fakes_od09.rerun_baseline_gate(env, platform="windows")
        out = gate.evaluate(run.inputs(mode="candidate", acceptance_path=env.acceptance, baseline=baseline))
        res = {{c["id"]: c["result"] for c in out["checks"]}}
        print(json.dumps({{"res": res, "release": out["release_gate_result"],
                          "later": sorted(m for m in sys.modules if m.startswith(BLOCKED))}}))
    """)
    result = subprocess.run(
        [sys.executable, "-c", script],
        capture_output=True,
        text=True,
        timeout=300,
    )
    assert result.returncode == 0, result.stderr
    got = json.loads(result.stdout.strip().splitlines()[-1])
    assert got["later"] == []
    assert (
        got["res"]["resources"]
        == got["res"]["min_effective_load"]
        == got["res"]["comparison_uncertainty"]
        == "PASS"
    )
    assert got["release"] == "PASS"


@pytest.mark.memory_only
def test_od09_freeze_imports_only_stage0():
    path = ROOT / "realhw" / "acceptance" / "od09_freeze.py"
    source = path.read_text(encoding="utf-8")
    modules = set()
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, ast.Import):
            modules.update(alias.name for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and node.level == 0:
            modules.add(node.module)
    allowed_extra = {"yaml", "realhw", "realhw.acceptance", "realhw.acceptance.gate"}
    assert {module for module in modules if module.split(".")[0] not in sys.stdlib_module_names} <= allowed_extra, modules
    for banned in ("tools.stage3", "sw_core", "stage_exits.json", "evidence/index.json"):
        assert banned not in source


@pytest.mark.memory_only
def test_freeze_refused_after_candidate_registered(tmp_path):
    env = _new_env(tmp_path)
    env.ledger.write_text(
        '{"item_id":"S1B-L3-MIXED-48H-WINDOWS","platform":"windows","run_id":"x",'
        '"started_at":"2026-11-19T00:00:00+00:00"}\n',
        encoding="utf-8",
    )
    before = env.acceptance.read_bytes()
    addenda_before = env.addenda.read_bytes()
    proposal = _make_proposal(env)
    od09 = _od09()
    with pytest.raises(od09.Od09Error) as error:
        od09.freeze(
            env.acceptance,
            proposal,
            decision_id="OD-09-F1",
            approved_by="owner",
            overrides={},
            stage0_index=env.stage0_index,
            evidence_root=env.evidence_root,
            ledger_path=env.ledger,
            addenda_path=env.addenda,
            now=fakes_od09.ts(20, 9),
        )
    assert error.value.code == "HARNESS_OD09_TOO_LATE"
    assert env.acceptance.read_bytes() == before
    assert env.addenda.read_bytes() == addenda_before


@pytest.mark.memory_only
def test_register_candidate_refused_before_freeze(tmp_path):
    env = _new_env(tmp_path)
    history = _seed_candidate_history(env)
    od09 = _od09()
    with pytest.raises(od09.Od09Error) as error:
        od09.register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="s1b-1",
            started_at=fakes_od09.ts(21, 0),
            ledger_path=env.ledger,
            **_candidate_history_anchor_kwargs(),
        )
    assert error.value.code == "HARNESS_OD09_NOT_FROZEN"
    assert sorted(error.value.detail) == sorted(
        f"{key} not frozen" for key in od09.DEFERRED_KEYS
    )
    assert env.ledger.read_bytes() == history


@pytest.mark.memory_only
def test_od09_env_baselines_present(tmp_path):
    env = _new_env(tmp_path)
    checker = fakes_od09.evidence_index_checker(env)
    od09 = _od09()
    for platform in od09.PLATFORMS:
        item, problems = checker.verify_item(
            env.stage0_index,
            od09.BASELINE_ITEMS[platform],
            root=env.evidence_root,
        )
        assert problems == []
        assert item["status"] == "present"


@pytest.mark.memory_only
def test_stage0_index_od09_item_ids():
    od09 = _od09()
    index_path = ROOT / "tests" / "acceptance" / "stage0_evidence_index.yaml"
    index = _load_yaml(index_path)
    items = {item["id"]: item for item in index["items"]}
    # 三個項目只有兩種合法登記：尚待擁有者（blocked_owner、沒有 sha256）或已登記證據（present、有 sha256）。
    for item_id in (*od09.BASELINE_ITEMS.values(), od09.FREEZE_ITEM):
        item = items[item_id]
        assert item["status"] in {"blocked_owner", "present"}, (item_id, item["status"])
        if item["status"] == "present":
            assert re.fullmatch(r"[0-9a-f]{64}", str(item["sha256"])), item_id
        else:
            assert item["sha256"] is None, item_id

    # 凍結以兩平台基線已登記為前提，凍結報告只會在門檻檔凍結之後產生：順序不得顛倒。
    acceptance = fakes_od09.load_acceptance_source()
    state = fakes_od09.acceptance_freeze_state(acceptance)
    present = {item_id for item_id in items if items[item_id]["status"] == "present"}
    if od09.FREEZE_ITEM in present:
        assert set(od09.BASELINE_ITEMS.values()) <= present
        assert state == "frozen"
    # 門檻檔凍結時記下的基線證據，必須就是索引登記的那一份（凍結後不得換檔或改登記）。
    if state == "frozen":
        for platform, item_id in od09.BASELINE_ITEMS.items():
            # 凍結以兩平台基線證據已登記為前提：門檻檔已凍結而索引仍是 blocked_owner，代表凍結 commit 漏了索引或證據檔。
            assert item_id in present, f"門檻檔已凍結，但索引的 {item_id} 尚未登記為 present"
            for key in od09.DEFERRED_KEYS:
                assert acceptance["thresholds"][key]["baseline_evidence"][platform] == {
                    "item_id": item_id,
                    "artifact_path": items[item_id]["artifact_path"],
                    "sha256": items[item_id]["sha256"],
                }, (key, platform)


@pytest.mark.memory_only
def test_baseline_stats_from_lr_mixed(tmp_path):
    env = _new_env(tmp_path)
    od09 = _od09()
    stats = od09.baseline_stats(
        env.linux_case_dir,
        platform="linux",
        release_manifest=env.linux_manifest,
    )
    workload = od09.workload(env.acceptance)
    start_t = next(row["t"] for row in env.linux_run.events if row.get("kind") == "start")
    stop_t = next(row["t"] for row in env.linux_run.events if row.get("kind") == "stop")
    assert stats.duration_s == int(stop_t - start_t)
    assert stats.duration_s >= workload["min_continuous_duration_s"]
    assert stats.hourly_done["COM0|agent:rhw0"]["hours"] == 48


@pytest.mark.memory_only
def test_spliced_baseline_rejected(tmp_path):
    env = _new_env(tmp_path)
    run = env.linux_run
    run.set_snapshots([
        row for row in run.snapshots
        if not 23 * 3600 <= row["t"] < 24 * 3600
    ])
    od09 = _od09()
    stats = od09.baseline_stats(
        env.linux_case_dir,
        platform="linux",
        release_manifest=env.linux_manifest,
    )
    problems = od09.validate_baseline(stats, acceptance_path=env.acceptance)
    assert any("snapshot gap" in problem for problem in problems)


@pytest.mark.memory_only
def test_short_baseline_rejected(tmp_path):
    env = _new_env(tmp_path)
    od09 = _od09()
    workload = od09.workload(env.acceptance)
    stats = replace(
        env.linux_stats,
        duration_s=workload["min_continuous_duration_s"] - 3600,
    )
    problems = od09.validate_baseline(stats, acceptance_path=env.acceptance)
    assert any("duration" in problem for problem in problems)


@pytest.mark.memory_only
def test_thresholds_read_from_workload(tmp_path):
    env = _new_env(tmp_path)
    acceptance = _load_yaml(env.acceptance)
    acceptance["workload"]["min_continuous_duration_s"] = 3600
    _write_yaml(env.acceptance, acceptance)
    stats = replace(env.linux_stats, duration_s=5400)
    problems = _od09().validate_baseline(stats, acceptance_path=env.acceptance)
    assert not any("duration" in problem for problem in problems)


@pytest.mark.memory_only
def test_rust_baseline_rejected(tmp_path):
    env = _new_env(tmp_path)
    stats = replace(env.linux_stats, daemon_implementation="rust")
    problems = _od09().validate_baseline(stats, acceptance_path=env.acceptance)
    assert any("daemon_implementation" in problem for problem in problems)


@pytest.mark.memory_only
def test_load_stop_rejected(tmp_path):
    env = _new_env(tmp_path)
    hourly_done = copy.deepcopy(env.linux_stats.hourly_done)
    hourly_done["COM0|agent:rhw0"]["min"] = 0
    stats = replace(env.linux_stats, hourly_done=hourly_done)
    problems = _od09().validate_baseline(stats, acceptance_path=env.acceptance)
    assert any("COM0|agent:rhw0" in problem for problem in problems)


@pytest.mark.memory_only
def test_proposal_formula_fixed(tmp_path):
    env = _new_env(tmp_path, linux_rss_peak=40000, linux_slope=10.0, interval=300)
    od09 = _od09()
    proposal = _make_proposal(env)
    thresholds = proposal["thresholds"]
    assert thresholds["resources"]["per_platform"]["linux"]["rss_peak_kb"] == 50000
    assert thresholds["resources"]["per_platform"]["linux"]["rss_slope_kb_per_h"] == 256
    assert thresholds["comparison_uncertainty"]["per_platform"]["linux"] == {
        "error_rate_abs_tolerance": 0.002,
        "throughput_ratio_tolerance": 0.02,
        "stuck_s_tolerance": 300,
        "max_reruns": 1,
    }
    assert thresholds["min_effective_load"]["per_platform"]["windows"]["max_idle_gap_s"] == 3600
    total = env.windows_stats.completed_total["COM0|agent:rhw0"]
    assert thresholds["min_effective_load"]["per_platform"]["windows"][
        "min_completed_per_board_source"
    ]["COM0|agent:rhw0"] == max(1, total // 2)
    proposal_keys = set(_keys(proposal))
    assert "tolerance" not in proposal_keys
    assert "rerun_rule" not in proposal_keys
    for platform, path in env.baseline_gates.items():
        assert proposal["baseline_artifacts"][platform]["release_gate_sha256"] == hashlib.sha256(
            path.read_bytes()
        ).hexdigest()
    assert set(od09.DEFERRED_KEYS) == set(thresholds)


@pytest.mark.memory_only
def test_per_platform_fields_match_acceptance():
    od09 = _od09()
    acceptance = _load_yaml(ROOT / "realhw" / "acceptance" / "longrun_acceptance.yaml")
    for key, fields in od09.PER_PLATFORM_FIELDS.items():
        for platform in od09.PLATFORMS:
            assert set(fields) == set(acceptance["thresholds"][key]["per_platform"][platform])


@pytest.mark.memory_only
def test_real_acceptance_roundtrip_propose_freeze_check_gate(tmp_path):
    env = _new_env(tmp_path)
    od09 = _od09()
    before = _load_yaml(env.acceptance)
    _freeze(env)
    assert od09.check_frozen_before(env.acceptance, fakes_od09.ts(21, 0)) == []

    frozen = _load_yaml(env.acceptance)
    threshold = frozen["thresholds"]["resources"]["per_platform"]["linux"]["rss_peak_kb"]
    baseline = fakes_od09.rerun_baseline_gate(env, platform="linux")
    run = fakes_od09.longrun_case(
        tmp_path / "candidate-pass",
        platform="linux",
        started_at=fakes_od09.ts(21, 0),
        rss_peak_kb=threshold - 1,
    )
    gate = _gate()
    passed = gate.evaluate(run.inputs(
        mode="candidate",
        acceptance_path=env.acceptance,
        baseline=baseline,
    ))
    passed_checks = {item["id"]: item["result"] for item in passed["checks"]}
    assert passed_checks["resources"] == "PASS"
    assert passed_checks["min_effective_load"] == "PASS"
    assert passed_checks["comparison_uncertainty"] == "PASS"
    assert passed["release_gate_result"] == "PASS"

    run.set_snapshots([dict(row, rss_kb=threshold + 1) for row in run.snapshots])
    failed = gate.evaluate(run.inputs(
        mode="candidate",
        acceptance_path=env.acceptance,
        baseline=baseline,
    ))
    assert next(item for item in failed["checks"] if item["id"] == "resources")["result"] == "FAIL"
    assert failed["release_gate_result"] == "FAIL"

    after = _load_yaml(env.acceptance)
    assert "deferred" not in json.dumps(after)
    for key in od09.DEFERRED_KEYS:
        assert set(after["thresholds"][key]["per_platform"]) == set(before["thresholds"][key]["per_platform"])
        assert all(value is not None for platform in od09.PLATFORMS
                   for value in after["thresholds"][key]["per_platform"][platform].values())
        assert set(after["thresholds"][key]) == set(before["thresholds"][key]) | {
            "frozen_at", "decision_id", "approved_by", "overrides", "proposal_sha256", "baseline_evidence"
        }


@pytest.mark.memory_only
def test_freeze_writes_only_deferred_and_bumps_revision(tmp_path):
    env = _new_env(tmp_path)
    od09 = _od09()
    before = _load_yaml(env.acceptance)
    proposal = _make_proposal(env)
    _freeze(env, proposal=proposal)
    after = _load_yaml(env.acceptance)
    assert after["revision"] != before["revision"]
    for key in od09.DEFERRED_KEYS:
        frozen = after["thresholds"][key]
        assert frozen["status"] == "frozen"
        assert frozen["decision_id"] == "OD-09-F1"
        assert frozen["per_platform"] == proposal["thresholds"][key]["per_platform"]
        evidence = frozen["baseline_evidence"]
        assert {evidence[p]["item_id"] for p in od09.PLATFORMS} == set(od09.BASELINE_ITEMS.values())
        for platform in od09.PLATFORMS:
            indexed, problems = fakes_od09.evidence_index_checker(env).verify_item(
                env.stage0_index, od09.BASELINE_ITEMS[platform], root=env.evidence_root
            )
            assert problems == []
            assert evidence[platform]["sha256"] == indexed["sha256"]
    original_without_revision = {key: value for key, value in before.items() if key != "revision"}
    updated_without_revision = {key: value for key, value in after.items() if key != "revision"}
    for key in before["thresholds"]:
        if key not in od09.DEFERRED_KEYS:
            assert updated_without_revision["thresholds"][key] == original_without_revision["thresholds"][key]
    for key in before:
        if key not in {"revision", "thresholds"}:
            assert updated_without_revision[key] == original_without_revision[key]
    _gate().load_acceptance(env.acceptance)


@pytest.mark.memory_only
def test_freeze_records_overrides(tmp_path):
    env = _new_env(tmp_path)
    proposal = _make_proposal(env)
    windows_value = copy.deepcopy(proposal["thresholds"]["resources"]["per_platform"]["windows"])
    overrides = {"resources.per_platform.linux.rss_peak_kb": 60000}
    _freeze(env, overrides=overrides, proposal=proposal)
    frozen = _load_yaml(env.acceptance)["thresholds"]["resources"]
    assert frozen["per_platform"]["linux"]["rss_peak_kb"] == 60000
    assert frozen["per_platform"]["windows"] == windows_value
    assert frozen["overrides"] == overrides
    assert "resources.per_platform.linux.rss_peak_kb" in env.addenda.read_text(encoding="utf-8")


@pytest.mark.memory_only
def test_freeze_rejects_unknown_override_path(tmp_path):
    for index, overrides in enumerate((
        {"resources.rss_budget.linux": 1},
        {"comparison_uncertainty.per_platform.linux.tolerance": 1},
    )):
        env = _new_env(tmp_path / str(index))
        proposal = _make_proposal(env)
        before = env.acceptance.read_bytes()
        addenda_before = env.addenda.read_bytes()
        od09 = _od09()
        with pytest.raises(od09.Od09Error) as error:
            od09.freeze(
                env.acceptance, proposal, decision_id="OD-09-F1", approved_by="owner",
                overrides=overrides, stage0_index=env.stage0_index, evidence_root=env.evidence_root,
                ledger_path=env.ledger, addenda_path=env.addenda, now=fakes_od09.ts(20, 9),
            )
        assert error.value.code == "HARNESS_OD09_BASELINE_INVALID"
        assert env.acceptance.read_bytes() == before
        assert env.addenda.read_bytes() == addenda_before


@pytest.mark.memory_only
def test_freeze_rejects_field_set_mismatch(tmp_path):
    env = _new_env(tmp_path / "acceptance")
    proposal = _make_proposal(env)
    acceptance = _load_yaml(env.acceptance)
    del acceptance["thresholds"]["resources"]["per_platform"]["windows"]["rss_slope_kb_per_h"]
    _write_yaml(env.acceptance, acceptance)
    _sync_baseline_references(env, proposal)
    _assert_freeze_invalid(
        env,
        proposal,
        detail_path="thresholds.resources.per_platform.windows.rss_slope_kb_per_h",
    )

    env = _new_env(tmp_path / "proposal")
    proposal = _make_proposal(env)
    del proposal["thresholds"]["resources"]["per_platform"]["windows"]["rss_slope_kb_per_h"]
    proposal["proposal_sha256"] = _proposal_digest(proposal)
    _assert_freeze_invalid(
        env,
        proposal,
        detail_path="thresholds.resources.per_platform.windows.rss_slope_kb_per_h",
    )


@pytest.mark.memory_only
def test_freeze_requires_present_baselines_in_stage0_index(tmp_path):
    def variant(name: str, mutate):
        env = _new_env(tmp_path / name)
        proposal = _make_proposal(env)
        mutate(env, proposal)
        _assert_freeze_invalid(env, proposal)

    def blocked_owner(env, _proposal):
        index = _load_yaml(env.stage0_index)
        item = next(item for item in index["items"] if item["id"] == _od09().BASELINE_ITEMS["windows"])
        item["status"] = "blocked_owner"
        _write_yaml(env.stage0_index, index)

    def bad_index_sha(env, _proposal):
        index = _load_yaml(env.stage0_index)
        item = next(item for item in index["items"] if item["id"] == _od09().BASELINE_ITEMS["windows"])
        item["sha256"] = "0" * 64
        _write_yaml(env.stage0_index, index)

    def failed_baseline(env, _proposal):
        gate_path = env.baseline_gates["windows"]
        value = _read_json(gate_path)
        value["baseline_result"] = "FAIL"
        _write_json(gate_path, value)
        _refresh_index_item(env, _od09().BASELINE_ITEMS["windows"])

    def candidate_mode(env, _proposal):
        gate_path = env.baseline_gates["windows"]
        value = _read_json(gate_path)
        value["mode"] = "candidate"
        _write_json(gate_path, value)
        _refresh_index_item(env, _od09().BASELINE_ITEMS["windows"])

    def stale_acceptance_hash(env, _proposal):
        gate_path = env.baseline_gates["windows"]
        value = _read_json(gate_path)
        value["acceptance"]["sha256"] = "f" * 64
        _write_json(gate_path, value)
        _refresh_index_item(env, _od09().BASELINE_ITEMS["windows"])

    def late_baseline(env, _proposal):
        gate_path = env.baseline_gates["windows"]
        value = _read_json(gate_path)
        value["run"]["ended_at_utc"] = fakes_od09.ts(20, 9)
        _write_json(gate_path, value)
        _refresh_index_item(env, _od09().BASELINE_ITEMS["windows"])

    def proposal_gate_mismatch(_env, proposal):
        proposal["baseline_artifacts"]["windows"]["release_gate_sha256"] = "f" * 64
        proposal["proposal_sha256"] = _proposal_digest(proposal)

    for name, mutate in (
        ("blocked", blocked_owner),
        ("index-sha", bad_index_sha),
        ("gate-fail", failed_baseline),
        ("candidate-mode", candidate_mode),
        ("acceptance-sha", stale_acceptance_hash),
        ("late", late_baseline),
        ("proposal-gate-sha", proposal_gate_mismatch),
    ):
        variant(name, mutate)


@pytest.mark.memory_only
def test_refreeze_refused(tmp_path):
    env = _new_env(tmp_path)
    _freeze(env)
    proposal = _make_proposal(env)
    od09 = _od09()
    with pytest.raises(od09.Od09Error) as error:
        od09.freeze(
            env.acceptance, proposal, decision_id="OD-09-F2", approved_by="owner",
            overrides={}, stage0_index=env.stage0_index, evidence_root=env.evidence_root,
            ledger_path=env.ledger, addenda_path=env.addenda, now=fakes_od09.ts(20, 10),
        )
    assert error.value.code == "HARNESS_OD09_TOO_LATE"


@pytest.mark.memory_only
def test_freeze_refused_on_malformed_ledger_line(tmp_path):
    env = _new_env(tmp_path)
    proposal = _make_proposal(env)
    env.ledger.write_text("{bad\n", encoding="utf-8")
    od09 = _od09()
    with pytest.raises(od09.Od09Error) as error:
        od09.freeze(
            env.acceptance, proposal, decision_id="OD-09-F1", approved_by="owner",
            overrides={}, stage0_index=env.stage0_index, evidence_root=env.evidence_root,
            ledger_path=env.ledger, addenda_path=env.addenda, now=fakes_od09.ts(20, 9),
        )
    assert error.value.code == "HARNESS_OD09_TOO_LATE"


@pytest.mark.memory_only
def test_tampered_proposal_rejected(tmp_path):
    env = _new_env(tmp_path / "value")
    proposal = _make_proposal(env)
    proposal["thresholds"]["resources"]["per_platform"]["linux"]["rss_peak_kb"] += 1
    _assert_freeze_invalid(env, proposal)

    env = _new_env(tmp_path / "revision")
    proposal = _make_proposal(env)
    proposal["acceptance_revision"] = "wrong-revision"
    proposal["proposal_sha256"] = _proposal_digest(proposal)
    _assert_freeze_invalid(env, proposal)


@pytest.mark.memory_only
def test_check_frozen_before(tmp_path):
    env = _new_env(tmp_path)
    od09 = _od09()
    assert sorted(od09.check_frozen_before(env.acceptance, fakes_od09.ts(21, 0))) == sorted(
        f"{key} not frozen" for key in od09.DEFERRED_KEYS
    )
    _freeze(env)
    assert od09.check_frozen_before(env.acceptance, "2026-11-20T09:00:01+00:00") == []
    assert sorted(od09.check_frozen_before(env.acceptance, "2026-11-20T08:59:59+00:00")) == sorted(
        f"{key} frozen after run start" for key in od09.DEFERRED_KEYS
    )


@pytest.mark.memory_only
def test_check_frozen_before_rejects_null_values(tmp_path):
    env = _new_env(tmp_path)
    _freeze(env)
    acceptance = _load_yaml(env.acceptance)
    od09 = _od09()
    expected = []
    for key in od09.DEFERRED_KEYS:
        for field in od09.PER_PLATFORM_FIELDS[key]:
            acceptance["thresholds"][key]["per_platform"]["windows"][field] = None
            expected.append(f"{key}.per_platform.windows.{field} missing")
    _write_yaml(env.acceptance, acceptance)
    problems = od09.check_frozen_before(env.acceptance, fakes_od09.ts(21, 0))
    for problem in expected:
        assert problem in problems
    assert any(problem.startswith("acceptance schema invalid: ") for problem in problems)
    assert problems != []


@pytest.mark.memory_only
def test_register_candidate_after_freeze_appends(tmp_path):
    env = _new_env(tmp_path)
    _freeze(env)
    history = _seed_candidate_history(env)
    od09 = _od09()
    registration = od09.register_candidate_start(
        env.acceptance,
        item_id="S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        run_id="s1b-1",
        started_at=fakes_od09.ts(21, 0),
        ledger_path=env.ledger,
        **_candidate_history_anchor_kwargs(),
    )
    record = registration["record"]
    checkpoint = registration["ledger_checkpoint"]
    ledger_bytes = env.ledger.read_bytes()
    rows = [json.loads(line) for line in ledger_bytes.decode("utf-8").split("\n") if line]
    acceptance = _load_yaml(env.acceptance)
    assert ledger_bytes.startswith(history)
    assert hashlib.sha256(ledger_bytes[:len(history)]).hexdigest() == _LEGACY_CANDIDATE_HISTORY_SHA256
    assert len(rows) == 3
    assert rows[:2] == [json.loads(line) for line in history.decode("utf-8").split("\n") if line]
    assert rows[2] == record
    assert checkpoint == {
        "sha256": hashlib.sha256(ledger_bytes).hexdigest(),
        "records": 3,
    }
    assert record["acceptance_revision"] == acceptance["revision"]
    assert record["acceptance_sha256"] == hashlib.sha256(env.acceptance.read_bytes()).hexdigest()
    before = env.ledger.read_bytes()
    with pytest.raises(od09.Od09Error) as error:
        od09.register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="s1b-too-early",
            started_at=fakes_od09.ts(20, 8),
            ledger_path=env.ledger,
            **_checkpoint_kwargs(checkpoint),
        )
    assert error.value.code == "HARNESS_OD09_NOT_FROZEN"
    assert env.ledger.read_bytes() == before


@pytest.mark.process_rpc
def test_candidate_checkpoint_cli_lifecycle_and_fail_closed(tmp_path):
    """CLI 初始化與兩次登記更新檢查點；遺失、過期、重複與崩潰尾段一律拒收。"""
    env = _new_env(tmp_path / "normal")
    _freeze(env)
    ledger = tmp_path / "managed" / "candidate_longrun_starts.ndjson"
    checkpoint = tmp_path / "managed" / "candidate_longrun_starts.od09-checkpoint.json"
    init = _run_od09_cli(
        "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
    )
    assert init.returncode == 0, init.stderr
    initial_doc = _cli_json(init)
    initial_checkpoint_bytes = checkpoint.read_bytes()
    initial_checkpoint = json.loads(initial_checkpoint_bytes)
    source_history = _candidate_history_bytes()
    assert ledger.read_bytes() == source_history
    assert initial_doc["ledger_checkpoint"] == {
        "sha256": hashlib.sha256(source_history).hexdigest(),
        "records": 2,
    }
    assert initial_checkpoint["ledger_path"] == str(ledger.resolve())
    assert initial_checkpoint["sha256"] == initial_doc["ledger_checkpoint"]["sha256"]
    assert initial_checkpoint["records"] == initial_doc["ledger_checkpoint"]["records"]

    def register(run_id: str, started_at: str, checkpoint_path: Path = checkpoint):
        return _run_od09_cli(
            "register-candidate", "--acceptance", env.acceptance,
            "--item", "S1B-L3-MIXED-48H-WINDOWS", "--platform", "windows",
            "--run-id", run_id, "--started-at", started_at,
            "--ledger", ledger, "--checkpoint-file", checkpoint_path,
        )

    first = register("checkpoint-run-1", "2026-11-22T07:08:09+08:00")
    assert first.returncode == 0, first.stderr
    first_doc = _cli_json(first)
    first_checkpoint_bytes = checkpoint.read_bytes()
    first_checkpoint = json.loads(first_checkpoint_bytes)
    assert first_doc["ledger_checkpoint"]["records"] == 3
    assert first_checkpoint["sha256"] == hashlib.sha256(ledger.read_bytes()).hexdigest()
    assert first_checkpoint["records"] == 3
    assert first_doc["record"]["started_at"] == "2026-11-22T07:08:09+08:00"

    second = register("checkpoint-run-2", "2026-11-22T08:09:10+08:00")
    assert second.returncode == 0, second.stderr
    second_doc = _cli_json(second)
    second_checkpoint_bytes = checkpoint.read_bytes()
    second_checkpoint = json.loads(second_checkpoint_bytes)
    assert second_doc["ledger_checkpoint"]["records"] == 4
    assert second_checkpoint["sha256"] == hashlib.sha256(ledger.read_bytes()).hexdigest()
    assert second_checkpoint["records"] == 4
    assert second_checkpoint_bytes != first_checkpoint_bytes != initial_checkpoint_bytes

    checkpoint_before = checkpoint.read_bytes()
    ledger_before = ledger.read_bytes()
    both_groups = _run_od09_cli(
        "register-candidate", "--acceptance", env.acceptance,
        "--item", "S1B-L3-MIXED-48H-WINDOWS", "--platform", "windows",
        "--run-id", "both-checkpoint-groups", "--started-at", "2026-11-22T09:10:11+00:00",
        "--ledger", ledger, "--checkpoint-file", checkpoint,
        "--history-sha256", second_checkpoint["sha256"],
        "--history-records", str(second_checkpoint["records"]),
    )
    assert both_groups.returncode != 0
    neither_group = _run_od09_cli(
        "register-candidate", "--acceptance", env.acceptance,
        "--item", "S1B-L3-MIXED-48H-WINDOWS", "--platform", "windows",
        "--run-id", "neither-checkpoint-group", "--started-at", "2026-11-22T09:10:11+00:00",
        "--ledger", ledger,
    )
    assert neither_group.returncode != 0
    assert ledger.read_bytes() == ledger_before
    assert checkpoint.read_bytes() == checkpoint_before

    other_ledger = tmp_path / "other" / "candidate_longrun_starts.ndjson"
    other_checkpoint = tmp_path / "other" / "candidate_longrun_starts.od09-checkpoint.json"
    other_init = _run_od09_cli(
        "init-candidate-ledger", "--ledger", other_ledger, "--checkpoint-file", other_checkpoint
    )
    assert other_init.returncode == 0, other_init.stderr
    wrong_ledger_checkpoint = _run_od09_cli(
        "register-candidate", "--acceptance", env.acceptance,
        "--item", "S1B-L3-MIXED-48H-WINDOWS", "--platform", "windows",
        "--run-id", "wrong-ledger-checkpoint", "--started-at", "2026-11-22T09:10:11+00:00",
        "--ledger", ledger, "--checkpoint-file", other_checkpoint,
    )
    assert wrong_ledger_checkpoint.returncode != 0
    assert ledger.read_bytes() == ledger_before
    assert checkpoint.read_bytes() == checkpoint_before

    from tools.stage3 import od09_consume

    assert od09_consume.earliest_candidate_start(
        {"entries": []}, ledger_path=ledger, checkpoint_file=checkpoint
    ) == "2026-11-21T10:46:00+00:00"

    ledger_before = ledger.read_bytes()
    checkpoint_before = checkpoint.read_bytes()
    naive = register("naive-run", "2026-11-22T09:10:11")
    assert naive.returncode != 0
    assert ledger.read_bytes() == ledger_before
    assert checkpoint.read_bytes() == checkpoint_before

    duplicate = register("checkpoint-run-1", "2026-11-22T10:11:12+00:00")
    assert duplicate.returncode != 0
    assert ledger.read_bytes() == ledger_before
    assert checkpoint.read_bytes() == checkpoint_before

    stale_checkpoint = tmp_path / "managed" / "stale.od09-checkpoint.json"
    stale_checkpoint.write_bytes(initial_checkpoint_bytes)
    stale = register("stale-checkpoint-run", "2026-11-22T10:11:12+00:00", stale_checkpoint)
    assert stale.returncode != 0
    assert ledger.read_bytes() == ledger_before
    assert checkpoint.read_bytes() == checkpoint_before

    checkpoint_before_loss = checkpoint.read_bytes()
    ledger.unlink()
    missing_register = register("missing-ledger-run", "2026-11-22T10:11:12+00:00")
    assert missing_register.returncode != 0
    assert not ledger.exists()
    missing_init = _run_od09_cli(
        "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
    )
    assert missing_init.returncode != 0
    assert not ledger.exists()
    assert checkpoint.read_bytes() == checkpoint_before_loss


@pytest.mark.process_rpc
def test_candidate_checkpoint_cli_refuses_existing_files_and_unanchored_tail(tmp_path):
    """初始化採排他建立；帳本已有未錨定尾段時 registration fail closed。"""
    existing_ledger = tmp_path / "existing-ledger.ndjson"
    existing_checkpoint = tmp_path / "existing.od09-checkpoint.json"
    existing_ledger.write_bytes(b"ledger sentinel\n")
    ledger_before = existing_ledger.read_bytes()
    rejected = _run_od09_cli(
        "init-candidate-ledger", "--ledger", existing_ledger,
        "--checkpoint-file", existing_checkpoint,
    )
    assert rejected.returncode != 0
    assert existing_ledger.read_bytes() == ledger_before
    assert not existing_checkpoint.exists()

    existing_ledger.unlink()
    existing_checkpoint.write_bytes(b"checkpoint sentinel\n")
    checkpoint_before = existing_checkpoint.read_bytes()
    rejected = _run_od09_cli(
        "init-candidate-ledger", "--ledger", existing_ledger,
        "--checkpoint-file", existing_checkpoint,
    )
    assert rejected.returncode != 0
    assert not existing_ledger.exists()
    assert existing_checkpoint.read_bytes() == checkpoint_before

    env = _new_env(tmp_path / "crash")
    _freeze(env)
    ledger = tmp_path / "crash-managed" / "candidate_longrun_starts.ndjson"
    checkpoint = tmp_path / "crash-managed" / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli(
        "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
    )
    assert initialized.returncode == 0, initialized.stderr
    checkpoint_before_tail = checkpoint.read_bytes()
    row = {
        "acceptance_revision": "2026-11-21.1",
        "acceptance_sha256": "e647d9080b8d19c66e78d9aff3e9d4379a2db6aaa3a2f278704d28389be5efe7",
        "item_id": "S1B-L3-MIXED-48H-WINDOWS",
        "platform": "windows",
        "run_id": "crash-window-unanchored-run",
        "started_at": "2026-11-22T00:00:00+00:00",
    }
    with ledger.open("ab") as stream:
        stream.write(json.dumps(row, sort_keys=True, separators=(",", ":")).encode("utf-8") + b"\n")
        stream.flush()
    ledger_before_reject = ledger.read_bytes()
    rejected = _run_od09_cli(
        "register-candidate", "--acceptance", env.acceptance,
        "--item", "S1B-L3-MIXED-48H-WINDOWS", "--platform", "windows",
        "--run-id", "after-crash-window", "--started-at", "2026-11-22T01:00:00+00:00",
        "--ledger", ledger, "--checkpoint-file", checkpoint,
    )
    assert rejected.returncode != 0
    assert ledger.read_bytes() == ledger_before_reject
    assert checkpoint.read_bytes() == checkpoint_before_tail


@pytest.mark.process_rpc
def test_timezone_registration_is_consumable_and_naive_attempt_is_atomic(tmp_path):
    """帶時區的真實 CLI 登記可交由 consumer 讀取；naive 登記不改帳本或檢查點。"""
    env = _new_env(tmp_path)
    _freeze(env)
    ledger = tmp_path / "managed" / "candidate_longrun_starts.ndjson"
    checkpoint = tmp_path / "managed" / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli(
        "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
    )
    assert initialized.returncode == 0, initialized.stderr
    registered = _run_od09_cli(
        "register-candidate", "--acceptance", env.acceptance,
        "--item", "S1B-L3-MIXED-48H-WINDOWS", "--platform", "windows",
        "--run-id", "timezone-integration-run", "--started-at", "2026-11-22T12:34:56+08:00",
        "--ledger", ledger, "--checkpoint-file", checkpoint,
    )
    assert registered.returncode == 0, registered.stderr
    registration = _cli_json(registered)
    assert registration["record"]["started_at"] == "2026-11-22T12:34:56+08:00"
    from tools.stage3 import od09_consume

    assert od09_consume.earliest_candidate_start(
        {"entries": []}, ledger_path=ledger, checkpoint_file=checkpoint
    ) == "2026-11-21T10:46:00+00:00"

    ledger_before = ledger.read_bytes()
    checkpoint_before = checkpoint.read_bytes()
    rejected = _run_od09_cli(
        "register-candidate", "--acceptance", env.acceptance,
        "--item", "S1B-L3-MIXED-48H-WINDOWS", "--platform", "windows",
        "--run-id", "naive-integration-run", "--started-at", "2026-11-22T13:00:00",
        "--ledger", ledger, "--checkpoint-file", checkpoint,
    )
    assert rejected.returncode != 0
    assert ledger.read_bytes() == ledger_before
    assert checkpoint.read_bytes() == checkpoint_before


@pytest.mark.memory_only
def test_register_candidate_rejects_naive_started_at_without_write(tmp_path):
    """registration 不得把無時區 started_at 寫入帳本。"""
    env = _new_env(tmp_path)
    _freeze(env)
    history = _seed_candidate_history(env)
    ledger_before = env.ledger.read_bytes()
    od09 = _od09()
    with pytest.raises(ValueError):
        od09.register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="naive-started-at",
            started_at="2026-11-22T12:34:56",
            ledger_path=env.ledger,
            **_candidate_history_anchor_kwargs(),
        )
    assert env.ledger.read_bytes() == ledger_before == history


@pytest.mark.memory_only
def test_register_candidate_rejects_uncheckpointed_tail(tmp_path):
    """前一檢查點之後已追加紀錄時，不得沿用舊檢查點繼續登記。"""
    env = _new_env(tmp_path)
    _freeze(env)
    _seed_candidate_history(env)
    initial_checkpoint = _candidate_history_anchor_kwargs()
    od09 = _od09()
    od09.register_candidate_start(
        env.acceptance,
        item_id="S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        run_id="first-checkpointed-run",
        started_at=fakes_od09.ts(21, 0),
        ledger_path=env.ledger,
        **initial_checkpoint,
    )
    before = env.ledger.read_bytes()
    with pytest.raises(ValueError):
        od09.register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="second-run-with-stale-checkpoint",
            started_at=fakes_od09.ts(21, 1),
            ledger_path=env.ledger,
            **initial_checkpoint,
        )
    assert env.ledger.read_bytes() == before


@pytest.mark.memory_only
def test_register_candidate_rejects_reused_run_id_after_truncated_append(tmp_path):
    """追加紀錄被整行截掉後，呼叫端保存的最新檢查點仍須阻止重用 run_id。"""
    env = _new_env(tmp_path)
    _freeze(env)
    history = _seed_candidate_history(env)
    registration = _od09().register_candidate_start(
        env.acceptance,
        item_id="S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        run_id="truncated-run-id",
        started_at=fakes_od09.ts(21, 0),
        ledger_path=env.ledger,
        **_candidate_history_anchor_kwargs(),
    )
    latest_checkpoint = registration["ledger_checkpoint"]
    env.ledger.write_bytes(history)
    with pytest.raises(ValueError):
        _od09().register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="truncated-run-id",
            started_at=fakes_od09.ts(21, 1),
            ledger_path=env.ledger,
            **_checkpoint_kwargs(latest_checkpoint),
        )
    assert env.ledger.read_bytes() == history


@pytest.mark.memory_only
@pytest.mark.parametrize("empty_anchor", [False, True], ids=["without-anchor", "empty-prefix-anchor"])
def test_register_candidate_rejects_missing_ledger_without_creating_it(tmp_path, empty_anchor):
    """不存在的正式帳本不得被 registration 當成空檔建立。"""
    env = _new_env(tmp_path)
    _freeze(env)
    env.ledger.unlink()
    kwargs = _empty_ledger_checkpoint_kwargs() if empty_anchor else {}
    with pytest.raises((OSError, ValueError)):
        _od09().register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id=f"missing-ledger-{empty_anchor}",
            started_at=fakes_od09.ts(21, 0),
            ledger_path=env.ledger,
            **kwargs,
        )
    assert not env.ledger.exists()


@pytest.mark.memory_only
def test_register_candidate_rejects_unknown_item_or_platform(tmp_path):
    od09 = _od09()
    for item_id, platform, run_id in (
        ("S0-L3-P0P1", "linux", "bad-item"),
        ("S3-L3-AB-48H-UNKNOWN", "linux", "unknown-s3"),
        ("S1B-L3-MIXED-48H-WINDOWS", "linux", "bad-platform"),
    ):
        case_dir = tmp_path / run_id
        case_dir.mkdir()
        env = _new_env(case_dir)
        _freeze(env)
        checkpoint = case_dir / "candidate.od09-checkpoint.json"
        history = _seed_checkpointed_candidate_history(env, checkpoint)
        before = env.ledger.read_bytes()
        checkpoint_before = checkpoint.read_bytes()
        expected_error = "只能登記於 windows" if run_id == "bad-platform" else "未知候選長跑項目"
        with pytest.raises(ValueError, match=expected_error):
            od09.register_candidate_start(
                env.acceptance,
                item_id=item_id,
                platform=platform,
                run_id=run_id,
                started_at=fakes_od09.ts(21, 0),
                ledger_path=env.ledger,
                checkpoint_file=checkpoint,
            )
        assert env.ledger.read_bytes() == before
        assert checkpoint.read_bytes() == checkpoint_before
        assert before == history

        control = od09.register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id=f"control-{run_id}",
            started_at=fakes_od09.ts(21, 0),
            ledger_path=env.ledger,
            checkpoint_file=checkpoint,
        )
        assert control["ledger_checkpoint"]["records"] == 3
        assert json.loads(checkpoint.read_bytes())["sha256"] == hashlib.sha256(env.ledger.read_bytes()).hexdigest()

    env = _new_env(tmp_path / "duplicate-control")
    _freeze(env)
    _seed_candidate_history(env)
    registration = od09.register_candidate_start(
        env.acceptance,
        item_id="S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        run_id="duplicate",
        started_at=fakes_od09.ts(21, 0),
        ledger_path=env.ledger,
        **_candidate_history_anchor_kwargs(),
    )
    checkpoint = registration["ledger_checkpoint"]
    before = env.ledger.read_bytes()
    with pytest.raises(ValueError):
        od09.register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="duplicate",
            started_at=fakes_od09.ts(21, 1),
            ledger_path=env.ledger,
            **_checkpoint_kwargs(checkpoint),
        )
    assert env.ledger.read_bytes() == before


@pytest.mark.memory_only
@pytest.mark.parametrize("duplicate_scope", ["historical-and-appended", "two-appended"])
def test_register_candidate_rejects_duplicate_run_ids_already_in_ledger(tmp_path, duplicate_scope):
    """既有 ledger 的歷史／追加列之間出現重複 run_id 時，registration 必須拒收。"""
    env = _new_env(tmp_path)
    _freeze(env)
    history = _seed_candidate_history(env)
    rows = [json.loads(line) for line in history.decode("utf-8").splitlines() if line]
    if duplicate_scope == "historical-and-appended":
        duplicate_rows = [rows[0]]
    else:
        duplicate_rows = [
            {
                "acceptance_revision": "2026-11-21.1",
                "acceptance_sha256": "e647d9080b8d19c66e78d9aff3e9d4379a2db6aaa3a2f278704d28389be5efe7",
                "item_id": "S1B-L3-MIXED-48H-WINDOWS",
                "platform": "windows",
                "run_id": "duplicate-appended-run",
                "started_at": fakes_od09.ts(21, 0),
            },
            {
                "acceptance_revision": "2026-11-21.1",
                "acceptance_sha256": "e647d9080b8d19c66e78d9aff3e9d4379a2db6aaa3a2f278704d28389be5efe7",
                "item_id": "S1B-L3-MIXED-48H-WINDOWS",
                "platform": "windows",
                "run_id": "duplicate-appended-run",
                "started_at": fakes_od09.ts(21, 1),
            },
        ]
    env.ledger.write_bytes(
        history + b"".join(
            (json.dumps(row, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
            for row in duplicate_rows
        )
    )
    anchor = {
        "history_sha256": hashlib.sha256(env.ledger.read_bytes()).hexdigest(),
        "history_records": len(rows) + len(duplicate_rows),
    }
    before = env.ledger.read_bytes()
    with pytest.raises(ValueError, match="run_id"):
        _od09().register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="new-unique-run",
            started_at=fakes_od09.ts(21, 2),
            ledger_path=env.ledger,
            **anchor,
        )
    assert env.ledger.read_bytes() == before


@pytest.mark.memory_only
@pytest.mark.parametrize(
    ("item_id", "platform"),
    [
        ("S3-L3-AB-48H-LINUX", "linux"),
        ("S3-L3-AB-48H-WINDOWS", "windows"),
    ],
)
def test_register_candidate_rejects_retired_s3_items(tmp_path, item_id, platform):
    env = _new_env(tmp_path / platform)
    _freeze(env)
    checkpoint = tmp_path / platform / "candidate.od09-checkpoint.json"
    history = _seed_checkpointed_candidate_history(env, checkpoint)
    before = env.ledger.read_bytes()
    checkpoint_before = checkpoint.read_bytes()
    with pytest.raises(ValueError, match="未知候選長跑項目"):
        _od09().register_candidate_start(
            env.acceptance,
            item_id=item_id,
            platform=platform,
            run_id=f"retired-{platform}-new-run",
            started_at=fakes_od09.ts(21, 0),
            ledger_path=env.ledger,
            checkpoint_file=checkpoint,
        )
    assert env.ledger.read_bytes() == before
    assert checkpoint.read_bytes() == checkpoint_before
    assert before == history

    control = _od09().register_candidate_start(
        env.acceptance,
        item_id="S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        run_id=f"retired-control-{platform}",
        started_at=fakes_od09.ts(21, 0),
        ledger_path=env.ledger,
        checkpoint_file=checkpoint,
    )
    assert control["ledger_checkpoint"]["records"] == 3
    assert json.loads(checkpoint.read_bytes())["sha256"] == hashlib.sha256(env.ledger.read_bytes()).hexdigest()


@pytest.mark.memory_only
def test_candidate_longrun_items_match_stage_exits_and_keep_only_stage1b_and_24():
    """OD-113 的唯一新候選集合為既有 Stage 1B 與 2.4，與出口目錄一致。"""
    od09 = _od09()
    catalog = json.loads((ROOT / "tests" / "acceptance" / "stage_exits.json").read_bytes())
    catalog_items = {
        item["item_id"]: item["platform"]
        for item in catalog["items"]
        if item["candidate_longrun"]
    }
    assert dict(od09.CANDIDATE_LONGRUN_ITEMS) == _EXPECTED_CANDIDATE_LONGRUN_ITEMS
    assert catalog_items == _EXPECTED_CANDIDATE_LONGRUN_ITEMS


@pytest.mark.memory_only
def test_candidate_longrun_history_sha_and_earliest_start_are_preserved():
    """P2 候選清單收斂不得改寫 OD-109 ledger 的 SHA、逐筆歷史或 earliest start。"""
    from datetime import datetime

    raw = _candidate_history_bytes()
    rows = [json.loads(line) for line in raw.decode("utf-8").split("\n") if line]
    starts = [datetime.fromisoformat(row["started_at"]) for row in rows]
    assert {row["item_id"] for row in rows} == {
        "S24-L3-LRMIXED-48H-LINUX",
        "S24-L3-LRMIXED-48H-WINDOWS",
    }
    assert len(rows) == 2
    assert min(starts).isoformat() == "2026-11-21T10:46:00+00:00"


@pytest.mark.memory_only
def test_history_with_retired_s3_id_does_not_allow_new_registration(tmp_path):
    """讀到歷史中的舊 S3 ID，不代表它仍可作為一次新的候選登記。"""
    env = _new_env(tmp_path / "history")
    _freeze(env)
    history = _seed_candidate_history(env)
    historical_s3 = {
        "acceptance_revision": "2026-11-21.1",
        "acceptance_sha256": "e647d9080b8d19c66e78d9aff3e9d4379a2db6aaa3a2f278704d28389be5efe7",
        "item_id": "S3-L3-AB-48H-LINUX",
        "platform": "linux",
        "run_id": "legacy-s3-linux-rc1",
        "started_at": "2026-11-21T10:47:00+00:00",
    }
    extended_history = history + (
        json.dumps(historical_s3, sort_keys=True, separators=(",", ":")) + "\n"
    ).encode("utf-8")
    env.ledger.write_bytes(extended_history)
    checkpoint = tmp_path / "history.od09-checkpoint.json"
    checkpoint.write_bytes(_checkpoint_bytes_for(env.ledger, extended_history))
    before = env.ledger.read_bytes()
    checkpoint_before = checkpoint.read_bytes()
    with pytest.raises(ValueError, match="未知候選長跑項目"):
        _od09().register_candidate_start(
            env.acceptance,
            item_id="S3-L3-AB-48H-LINUX",
            platform="linux",
            run_id="new-s3-run-after-retirement",
            started_at=fakes_od09.ts(21, 11),
            ledger_path=env.ledger,
            checkpoint_file=checkpoint,
        )
    assert env.ledger.read_bytes() == before
    assert checkpoint.read_bytes() == checkpoint_before

    control = _od09().register_candidate_start(
        env.acceptance,
        item_id="S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        run_id="historical-s3-control",
        started_at=fakes_od09.ts(21, 11),
        ledger_path=env.ledger,
        checkpoint_file=checkpoint,
    )
    assert control["ledger_checkpoint"]["records"] == 4
    assert json.loads(checkpoint.read_bytes())["sha256"] == hashlib.sha256(env.ledger.read_bytes()).hexdigest()


@pytest.mark.memory_only
def test_register_candidate_rejects_truncated_history_before_append(tmp_path):
    """缺少尾端 LF 的歷史帳本視為截短，拒絕 append 以免破壞 NDJSON 前綴。"""
    env = _new_env(tmp_path)
    _freeze(env)
    history = _seed_candidate_history(env)
    env.ledger.write_bytes(history[:-1])
    before = env.ledger.read_bytes()
    with pytest.raises(ValueError):
        _od09().register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="after-truncated-history",
            started_at=fakes_od09.ts(21, 11),
            ledger_path=env.ledger,
            **_candidate_history_anchor_kwargs(),
        )
    assert env.ledger.read_bytes() == before


@pytest.mark.memory_only
def test_register_candidate_rejects_wrong_historical_prefix(tmp_path):
    """合法 NDJSON 若與凍結歷史錨點不同，仍屬錯帳本，不得接續登記。"""
    env = _new_env(tmp_path)
    _freeze(env)
    rows = [json.loads(line) for line in _candidate_history_bytes().decode("utf-8").split("\n") if line]
    rows[0]["run_id"] = "substituted-history-run"
    wrong_prefix = (
        "".join(json.dumps(row, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n" for row in rows)
    ).encode("utf-8")
    env.ledger.write_bytes(wrong_prefix)
    before = env.ledger.read_bytes()
    with pytest.raises(ValueError):
        _od09().register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="after-wrong-history",
            started_at=fakes_od09.ts(21, 11),
            ledger_path=env.ledger,
            **_candidate_history_anchor_kwargs(),
        )
    assert env.ledger.read_bytes() == before


@pytest.mark.memory_only
def test_register_candidate_flushes_and_fsyncs_append(tmp_path, monkeypatch):
    """每次候選帳本 append 都必須 flush 後 fsync，確保已回報登記落盤。"""
    env = _new_env(tmp_path)
    _freeze(env)
    _seed_candidate_history(env)
    od09 = _od09()
    calls = []
    monkeypatch.setattr(od09.os, "fsync", lambda fd: calls.append(fd))
    od09.register_candidate_start(
        env.acceptance,
        item_id="S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        run_id="fsynced-candidate",
        started_at=fakes_od09.ts(21, 11),
        ledger_path=env.ledger,
        **_candidate_history_anchor_kwargs(),
    )
    assert len(calls) == 1


@pytest.mark.memory_only
def test_addenda_append_only(tmp_path):
    first = _new_env(tmp_path / "first")
    second = _new_env(tmp_path / "second")
    second.addenda = first.addenda
    _freeze(first)
    prefix = first.addenda.read_bytes()
    _freeze(second)
    result = first.addenda.read_bytes()
    assert result.startswith(prefix)
    assert result[len(prefix):].count("OD-09 延後項凍結".encode("utf-8")) == 1


@pytest.mark.memory_only
def test_od09_cli_exit_codes(tmp_path, capsys):
    env = _new_env(tmp_path)
    od09 = _od09()
    assert od09.main([
        "check", "--acceptance", str(env.acceptance), "--run-started-at", fakes_od09.ts(21, 0)
    ]) == 1
    _freeze(env)
    assert od09.main([
        "check", "--acceptance", str(env.acceptance), "--run-started-at", fakes_od09.ts(21, 0)
    ]) == 0

    un_frozen = _new_env(tmp_path / "unfrozen")
    assert od09.main([
        "register-candidate", "--acceptance", str(un_frozen.acceptance),
        "--item", "S1B-L3-MIXED-48H-WINDOWS", "--platform", "windows",
        "--run-id", "blocked", "--started-at", fakes_od09.ts(21, 0),
        "--ledger", str(un_frozen.ledger),
        "--history-sha256", hashlib.sha256(b"").hexdigest(), "--history-records", "0",
    ]) == 5
    output = json.loads(capsys.readouterr().out.strip().splitlines()[-1])
    assert output["reason_code"] == "HARNESS_OD09_NOT_FROZEN"
    history = _seed_candidate_history(env)
    checkpoint = tmp_path / "candidate.od09-checkpoint.json"
    checkpoint.write_bytes(_checkpoint_bytes_for(env.ledger, history))
    ledger_before = env.ledger.read_bytes()
    checkpoint_before = checkpoint.read_bytes()
    assert od09.main([
        "register-candidate", "--acceptance", str(env.acceptance),
        "--item", "unknown", "--platform", "windows", "--run-id", "unknown",
        "--started-at", fakes_od09.ts(21, 0), "--ledger", str(env.ledger),
        "--checkpoint-file", str(checkpoint),
    ]) == 2
    unknown_output = capsys.readouterr()
    assert "未知候選長跑項目：unknown" in unknown_output.err
    assert env.ledger.read_bytes() == ledger_before
    assert checkpoint.read_bytes() == checkpoint_before
    assert od09.main([
        "register-candidate", "--acceptance", str(env.acceptance),
        "--item", "S1B-L3-MIXED-48H-WINDOWS", "--platform", "windows",
        "--run-id", "unknown-control", "--started-at", fakes_od09.ts(21, 0),
        "--ledger", str(env.ledger), "--checkpoint-file", str(checkpoint),
    ]) == 0
    assert json.loads(checkpoint.read_bytes())["sha256"] == hashlib.sha256(env.ledger.read_bytes()).hexdigest()


@pytest.mark.memory_only
def test_od09_procedure_doc():
    path = ROOT / "docs" / "rust-refactor" / "procedures" / "od09-deferred-freeze.md"
    text = path.read_text(encoding="utf-8")
    assert "S1B-L3-MIXED-48H-WINDOWS" in text
    assert "Stage 0 出口" in text
    assert "register-candidate" in text
    assert "python3 -m tools.stage3 od09" not in text
    assert "S3-L3-AB-48H-LINUX" not in text
    assert "S3-L3-AB-48H-WINDOWS" not in text
    assert "checkout 外" in text
    assert "ledger_checkpoint.sha256" in text
    assert "ledger_checkpoint.records" in text
    assert not any(
        line.startswith(("if ", "cp ", "mkdir ", "test "))
        for line in _doc_bash_lines()
    )

    od09 = _od09()
    parser = od09.build_parser()
    in_bash = False
    commands = []
    fence = chr(96) * 3
    for line in text.splitlines():
        if line.strip().startswith(fence + "bash"):
            in_bash = True
            continue
        if in_bash and line.strip().startswith(fence):
            in_bash = False
            continue
        stripped = line.strip()
        if in_bash and stripped.startswith("python3 -m realhw.acceptance.od09_freeze "):
            words = shlex.split(stripped)
            words = ["2" if word == "$OD09_HISTORY_RECORDS" else word for word in words]
            parser.parse_args(words[3:])
            commands.append(words[3])
    assert set(commands) >= {"stats", "propose", "freeze", "check", "register-candidate"}

    plan_05 = (ROOT / "docs" / "rust-refactor" / "plans" / "05-stage1b-rust-cli-mgmt.md").read_text(
        encoding="utf-8"
    )
    plan_09 = (ROOT / "docs" / "rust-refactor" / "plans" / "09-slice24-transfer-flash.md").read_text(
        encoding="utf-8"
    )
    replacement_ref = "現行程序見 `procedures/od09-deferred-freeze.md`"
    assert replacement_ref + "；本段登記命令已不適用。" in plan_05
    assert replacement_ref + "；本表第 8 列登記命令已不適用。" in plan_09


def _doc_bash_lines() -> list[str]:
    path = ROOT / "docs" / "rust-refactor" / "procedures" / "od09-deferred-freeze.md"
    fence = chr(96) * 3
    in_bash = False
    lines: list[str] = []
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.strip().startswith(fence + "bash"):
            in_bash = True
            continue
        if in_bash and line.strip().startswith(fence):
            in_bash = False
            continue
        if in_bash:
            lines.append(line.strip())
    return lines


@pytest.mark.process_rpc
def test_od09_runbook_registration_example_executes_with_nonempty_history(tmp_path):
    """現行 runbook 的初始化與登記兩個命令以 CLI 子程序實際執行。"""
    import os

    env = _new_env(tmp_path)
    _freeze(env)
    ledger = tmp_path / "runbook" / "candidate_longrun_starts.ndjson"
    checkpoint = tmp_path / "runbook" / "candidate_longrun_starts.od09-checkpoint.json"
    run_started_at = fakes_od09.ts(22, 0)
    init_command = next(
        line for line in _doc_bash_lines()
        if line.startswith("python3 -m realhw.acceptance.od09_freeze init-candidate-ledger ")
    )
    register_command = next(
        line for line in _doc_bash_lines()
        if line.startswith("python3 -m realhw.acceptance.od09_freeze register-candidate ")
    )
    init_words = shlex.split(init_command)
    register_words = shlex.split(register_command)
    assert "--checkpoint-file" in init_words
    assert "--checkpoint-file" in register_words
    assert "--history-sha256" not in register_words
    assert "--history-records" not in register_words
    substitutions = {
        "$ACCEPTANCE": str(env.acceptance),
        "$OD09_LEDGER": str(ledger),
        "$OD09_CHECKPOINT": str(checkpoint),
        "$RUN_ID": "runbook-example-run",
        "$RUN_STARTED_AT": run_started_at,
    }
    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (os.pathsep + existing_pythonpath if existing_pythonpath else "")
    init_args = [substitutions.get(word, word) for word in init_words[3:]]
    init_result = subprocess.run(
        [sys.executable, "-m", "realhw.acceptance.od09_freeze", *init_args],
        cwd=ROOT, env=child_env, capture_output=True, text=True, check=False, timeout=60,
    )
    assert init_result.returncode == 0, init_result.stderr
    init_output = json.loads(init_result.stdout)
    assert init_output["ledger_checkpoint"] == {"sha256": _LEGACY_CANDIDATE_HISTORY_SHA256, "records": 2}

    register_args = [substitutions.get(word, word) for word in register_words[3:]]
    result = subprocess.run(
        [sys.executable, "-m", "realhw.acceptance.od09_freeze", *register_args],
        cwd=ROOT, env=child_env, capture_output=True, text=True, check=False, timeout=60,
    )
    assert result.returncode == 0, result.stderr
    output = json.loads(result.stdout)
    assert output["ok"] is True
    assert output["record"]["run_id"] == "runbook-example-run"
    assert output["ledger_checkpoint"] == {
        "sha256": hashlib.sha256(ledger.read_bytes()).hexdigest(),
        "records": 3,
    }
    checkpoint_doc = json.loads(checkpoint.read_bytes())
    assert checkpoint_doc["ledger_path"] == str(ledger.resolve())
    assert checkpoint_doc["sha256"] == output["ledger_checkpoint"]["sha256"]
    assert checkpoint_doc["records"] == output["ledger_checkpoint"]["records"]
    assert ledger.read_bytes().startswith(_candidate_history_bytes())


@pytest.mark.memory_only
def test_od09_procedure_doc_gate_baseline_reruns_carry_wal_dir():
    """文件中的 gate 基線重跑必須帶 --wal-dir（缺漏時安全檢查 INSUFFICIENT_EVIDENCE，見 Review）。"""
    baseline_lines = [
        line for line in _doc_bash_lines()
        if line.startswith("python3 -m realhw.acceptance.gate ") and "--mode baseline" in line
    ]
    assert len(baseline_lines) == 2
    assert all("--wal-dir" in line for line in baseline_lines)
    text = (ROOT / "docs" / "rust-refactor" / "procedures" / "od09-deferred-freeze.md").read_text(encoding="utf-8")
    assert "EVIDENCE_ROOT" in text and "check_evidence_index.py" in text


@pytest.mark.memory_only
def test_baseline_stats_accepts_non_grid_snapshot_times(tmp_path):
    """引擎快照非整點（首快照 t≈1 s、間隔 300.5 s、無末快照）時，時長與 gate 的連續時長一致，不得誤判不足。"""
    env = _new_env(tmp_path)
    od09 = _od09()
    run = env.linux_run
    rows = run.snapshots[:-1]
    run.set_snapshots([dict(row, t=1 + index * 300.5) for index, row in enumerate(rows)])
    stats = od09.baseline_stats(env.linux_case_dir, platform="linux", release_manifest=env.linux_manifest)
    start_t = next(row["t"] for row in run.events if row.get("kind") == "start")
    stop_t = next(row["t"] for row in run.events if row.get("kind") == "stop")
    assert stats.duration_s == int(stop_t - start_t)
    assert stats.duration_s >= od09.workload(env.acceptance)["min_continuous_duration_s"]
    assert od09.validate_baseline(stats, acceptance_path=env.acceptance) == []


@pytest.mark.memory_only
def test_baseline_stats_requires_single_start_and_stop(tmp_path):
    env = _new_env(tmp_path)
    od09 = _od09()
    env.linux_run.set_events([row for row in env.linux_run.events if row["kind"] != "stop"])
    with pytest.raises(ValueError, match="start"):
        od09.baseline_stats(env.linux_case_dir, platform="linux", release_manifest=env.linux_manifest)


@pytest.mark.memory_only
def test_propose_rejects_swapped_platform_labels(tmp_path):
    env = _new_env(tmp_path)
    od09 = _od09()
    with pytest.raises(ValueError, match="不得互換"):
        od09.propose(env.windows_stats, env.linux_stats, baseline_gates=env.baseline_gates)


@pytest.mark.memory_only
def test_propose_rejects_violating_stats(tmp_path):
    env = _new_env(tmp_path)
    od09 = _od09()
    stats = replace(env.linux_stats, daemon_implementation="rust")
    with pytest.raises(ValueError, match="拒絕提案"):
        od09.propose(stats, env.windows_stats, baseline_gates=env.baseline_gates)


@pytest.mark.memory_only
def test_propose_rejects_mismatched_baseline_gate(tmp_path):
    env = _new_env(tmp_path)
    od09 = _od09()
    gates = dict(env.baseline_gates)
    gates["windows"] = env.baseline_gates["linux"]
    with pytest.raises(ValueError, match="windows 基線 gate"):
        od09.propose(env.linux_stats, env.windows_stats, baseline_gates=gates)


@pytest.mark.memory_only
def test_stats_cli_writes_nothing_on_violation(tmp_path, capsys):
    env = _new_env(tmp_path)
    od09 = _od09()
    manifest = tmp_path / "rust-manifest.json"
    _write_json(manifest, {"components": {"daemon": {"implementation": "rust"}}})
    out = tmp_path / "stats-linux.json"
    code = od09.main([
        "stats", "--case-dir", str(env.linux_case_dir), "--platform", "linux",
        "--release-manifest", str(manifest), "--out", str(out),
    ])
    assert code == 1
    assert not out.exists()
    assert json.loads(capsys.readouterr().out.strip().splitlines()[-1])["ok"] is False


@pytest.mark.memory_only
def test_propose_cli_rejects_violating_stats(tmp_path, capsys):
    env = _new_env(tmp_path)
    od09 = _od09()
    linux_stats = tmp_path / "linux-stats.json"
    _write_json(linux_stats, asdict(replace(env.linux_stats, daemon_implementation="rust")))
    windows_stats = tmp_path / "windows-stats.json"
    _write_json(windows_stats, asdict(env.windows_stats))
    code = od09.main([
        "propose", "--linux-stats", str(linux_stats), "--windows-stats", str(windows_stats),
        "--baseline-gate", f"linux={env.baseline_gates['linux']}",
        "--baseline-gate", f"windows={env.baseline_gates['windows']}",
        "--out", str(tmp_path / "proposal.json"),
    ])
    assert code == 1
    assert not (tmp_path / "proposal.json").exists()


@pytest.mark.memory_only
def test_freeze_rejects_missing_ledger(tmp_path):
    env = _new_env(tmp_path)
    proposal = _make_proposal(env)
    env.ledger.unlink()
    od09 = _od09()
    before = env.acceptance.read_bytes()
    with pytest.raises(ValueError, match="ledger 不存在"):
        od09.freeze(
            env.acceptance, proposal, decision_id="OD-09-F1", approved_by="owner", overrides={},
            stage0_index=env.stage0_index, evidence_root=env.evidence_root, ledger_path=env.ledger,
            addenda_path=env.addenda, now=fakes_od09.ts(20, 9),
        )
    assert env.acceptance.read_bytes() == before


@pytest.mark.memory_only
def test_freeze_treats_non_utf8_ledger_as_too_late(tmp_path):
    env = _new_env(tmp_path)
    proposal = _make_proposal(env)
    env.ledger.write_bytes(b"\xff\xfe\n")
    od09 = _od09()
    before = env.acceptance.read_bytes()
    with pytest.raises(od09.Od09Error) as error:
        od09.freeze(
            env.acceptance, proposal, decision_id="OD-09-F1", approved_by="owner", overrides={},
            stage0_index=env.stage0_index, evidence_root=env.evidence_root, ledger_path=env.ledger,
            addenda_path=env.addenda, now=fakes_od09.ts(20, 9),
        )
    assert error.value.code == "HARNESS_OD09_TOO_LATE"
    assert env.acceptance.read_bytes() == before


@pytest.mark.memory_only
def test_freeze_rejects_backdated_now(tmp_path):
    env = _new_env(tmp_path)
    proposal = _make_proposal(env)
    proposal["generated_at"] = fakes_od09.ts(20, 10)
    proposal["proposal_sha256"] = _proposal_digest(proposal)
    od09 = _od09()
    before = env.acceptance.read_bytes()
    with pytest.raises(od09.Od09Error) as error:
        od09.freeze(
            env.acceptance, proposal, decision_id="OD-09-F1", approved_by="owner", overrides={},
            stage0_index=env.stage0_index, evidence_root=env.evidence_root, ledger_path=env.ledger,
            addenda_path=env.addenda, now=fakes_od09.ts(20, 9),
        )
    assert error.value.code == "HARNESS_OD09_BASELINE_INVALID"
    assert any("回填" in item for item in error.value.detail)
    assert env.acceptance.read_bytes() == before


@pytest.mark.memory_only
def test_freeze_stores_utc_frozen_at(tmp_path):
    env = _new_env(tmp_path)
    _freeze(env, now="2026-11-20T10:00:00+01:00")
    frozen = _load_yaml(env.acceptance)["thresholds"]
    assert all(frozen[key]["frozen_at"] == "2026-11-20T09:00:00+00:00" for key in _od09().DEFERRED_KEYS)


@pytest.mark.memory_only
def test_freeze_preflight_rejects_unwritable_addenda_before_replace(tmp_path):
    env = _new_env(tmp_path)
    proposal = _make_proposal(env)
    before = env.acceptance.read_bytes()
    env.addenda.unlink()
    env.addenda.mkdir()
    od09 = _od09()
    with pytest.raises(OSError):
        od09.freeze(
            env.acceptance, proposal, decision_id="OD-09-F1", approved_by="owner", overrides={},
            stage0_index=env.stage0_index, evidence_root=env.evidence_root, ledger_path=env.ledger,
            addenda_path=env.addenda, now=fakes_od09.ts(20, 9),
        )
    assert env.acceptance.read_bytes() == before
    env.addenda.rmdir()
    env.addenda.write_text("| decision_id | 主題 | 日期 | 內容 |\n", encoding="utf-8")
    report, _ = _freeze(env, proposal=proposal)
    assert report["revision"] != "" and env.acceptance.read_bytes() != before


@pytest.mark.memory_only
def test_freeze_retries_after_addenda_failure(tmp_path, monkeypatch):
    """門檻檔已凍結但附加列失敗：同一提案重跑補寫附加列並回傳同一份報告，不得回報 TOO_LATE。"""
    env = _new_env(tmp_path)
    proposal = _make_proposal(env)
    od09 = _od09()
    real_append = od09._append_addenda
    calls = {"count": 0}

    def flaky_append(path, row):
        calls["count"] += 1
        if calls["count"] == 1:
            raise OSError("simulated addenda write failure")
        return real_append(path, row)

    monkeypatch.setattr(od09, "_append_addenda", flaky_append)
    options = dict(
        decision_id="OD-09-F1", approved_by="owner", overrides={},
        stage0_index=env.stage0_index, evidence_root=env.evidence_root, ledger_path=env.ledger,
        addenda_path=env.addenda, now=fakes_od09.ts(20, 9),
    )
    with pytest.raises(OSError):
        od09.freeze(env.acceptance, proposal, **options)
    frozen_bytes = env.acceptance.read_bytes()
    assert "OD-09 延後項凍結" not in env.addenda.read_text(encoding="utf-8")
    report = od09.freeze(env.acceptance, proposal, **options)
    assert env.acceptance.read_bytes() == frozen_bytes
    assert report["acceptance_sha256"] == hashlib.sha256(frozen_bytes).hexdigest()
    assert env.addenda.read_text(encoding="utf-8").count("OD-09 延後項凍結") == 1


@pytest.mark.memory_only
def test_addenda_row_escapes_pipe_characters(tmp_path):
    env = _new_env(tmp_path)
    proposal = _make_proposal(env)
    _od09().freeze(
        env.acceptance, proposal, decision_id="OD-09|F1", approved_by="a|b", overrides={},
        stage0_index=env.stage0_index, evidence_root=env.evidence_root, ledger_path=env.ledger,
        addenda_path=env.addenda, now=fakes_od09.ts(20, 9),
    )
    text = env.addenda.read_text(encoding="utf-8")
    assert r"| OD-09\|F1 | OD-09 延後項凍結 |" in text
    assert r"approved_by=a\|b" in text


@pytest.mark.memory_only
@pytest.mark.parametrize("field,value", [
    ("frozen_at", ""),
    ("decision_id", ""),
    ("approved_by", ""),
    ("proposal_sha256", "not-a-hash"),
    ("baseline_evidence", {}),
    ("overrides", {"resources.rss_budget.linux": 1}),
    ("baseline_evidence", {
        "linux": {"item_id": "S0-L3-BASELINE-WINDOWS-48H", "artifact_path": "x", "sha256": "0" * 64},
        "windows": {"item_id": "S0-L3-BASELINE-WINDOWS-48H", "artifact_path": "x", "sha256": "0" * 64},
    }),
])
def test_schema_rejects_forged_freeze_record(tmp_path, field, value):
    """凍結紀錄欄位不得以空值或格式錯誤的內容通過 gate 的 schema（單一寫入者需工具可核對）。"""
    env = _new_env(tmp_path)
    _freeze(env)
    acceptance = _load_yaml(env.acceptance)
    acceptance["thresholds"]["resources"][field] = value
    _write_yaml(env.acceptance, acceptance)
    with pytest.raises(ValueError, match="不符 schema"):
        _gate().load_acceptance(env.acceptance)


@pytest.mark.memory_only
def test_cli_missing_inputs_exit_2(tmp_path):
    env = _new_env(tmp_path)
    od09 = _od09()
    assert od09.main([
        "check", "--acceptance", str(tmp_path / "missing.yaml"), "--run-started-at", fakes_od09.ts(21, 0),
    ]) == 2
    assert od09.main([
        "freeze", "--acceptance", str(env.acceptance), "--proposal", str(tmp_path / "missing.json"),
        "--decision-id", "OD-09-F1", "--approved-by", "owner", "--stage0-index", str(env.stage0_index),
        "--evidence-root", str(env.evidence_root), "--ledger", str(env.ledger), "--addenda", str(env.addenda),
        "--out", str(tmp_path / "report.json"),
    ]) == 2


@pytest.mark.process_rpc
def test_register_candidate_concurrent_duplicate_run_id_rejected(tmp_path):
    """兩個程序同時以同一 run_id 登記：ledger 鎖須使恰有一筆成功，另一筆回報重複。"""
    env = _new_env(tmp_path)
    _freeze(env)
    history = _seed_candidate_history(env)
    history_anchor = _candidate_history_anchor_kwargs()
    go = tmp_path / "go"
    script = textwrap.dedent(f"""
        import sys, time
        from pathlib import Path
        sys.path.insert(0, {str(ROOT)!r})
        from realhw.acceptance import od09_freeze
        go = Path({str(go)!r})
        while not go.exists():
            time.sleep(0.01)
        try:
            od09_freeze.register_candidate_start(
                Path({str(env.acceptance)!r}), item_id="S1B-L3-MIXED-48H-WINDOWS", platform="windows",
                run_id="dup", started_at={fakes_od09.ts(21, 0)!r}, ledger_path=Path({str(env.ledger)!r}),
                history_sha256={history_anchor['history_sha256']!r}, history_records={history_anchor['history_records']!r},
            )
            print("ok")
        except ValueError:
            print("duplicate")
    """)
    procs = [
        subprocess.Popen([sys.executable, "-c", script], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        for _ in range(2)
    ]
    go.write_bytes(b"go")
    outputs = []
    for proc in procs:
        stdout, stderr = proc.communicate(timeout=120)
        assert proc.returncode == 0, stderr
        outputs.append(stdout.strip())
    assert sorted(outputs) == ["duplicate", "ok"]
    ledger_bytes = env.ledger.read_bytes()
    assert ledger_bytes.startswith(history)
    assert hashlib.sha256(ledger_bytes[:len(history)]).hexdigest() == _LEGACY_CANDIDATE_HISTORY_SHA256
    assert len([line for line in ledger_bytes.split(b"\n") if line]) == 3


@pytest.mark.process_rpc
def test_init_candidate_ledger_normalizes_parent_traversal_before_lock(tmp_path):
    """初始化以解析後的帳本路徑建鎖，檢查點記錄實際帳本路徑。"""
    parent = tmp_path / "initialized"
    (parent / "sub").mkdir(parents=True)
    ledger = parent / "candidate_longrun_starts.ndjson"
    checkpoint = parent / "candidate_longrun_starts.od09-checkpoint.json"
    spelled_ledger = parent / "sub" / ".." / ledger.name
    spelled_checkpoint = parent / "sub" / ".." / checkpoint.name

    initialized = _run_od09_cli(
        "init-candidate-ledger", "--ledger", spelled_ledger, "--checkpoint-file", spelled_checkpoint
    )

    assert initialized.returncode == 0, initialized.stderr
    checkpoint_doc = json.loads(checkpoint.read_bytes())
    assert checkpoint_doc["ledger_path"] == str(ledger.resolve())
    assert ledger.read_bytes() == _candidate_history_bytes()
    assert ledger.with_name(ledger.name + ".lock").exists()


@pytest.mark.process_rpc
@pytest.mark.parametrize("alias_style", ["parent-traversal", "relative-and-absolute"])
def test_register_candidate_path_aliases_share_lock_and_checkpoint(tmp_path, alias_style):
    """必跑路徑別名以同一把鎖互斥，CLI 回執與完整檢查點保持一致。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    if alias_style == "parent-traversal":
        directory = tmp_path / "traversal"
        (directory / "sub").mkdir(parents=True)
        ledger = directory / "candidate_longrun_starts.ndjson"
        checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
        ledger_arguments = [ledger, directory / "sub" / ".." / ledger.name]
        working_directories = [tmp_path, tmp_path]
    else:
        directory = tmp_path / "relative"
        (directory / "other-cwd").mkdir(parents=True)
        ledger = directory / "managed" / "candidate_longrun_starts.ndjson"
        checkpoint = directory / "managed" / "candidate_longrun_starts.od09-checkpoint.json"
        ledger_arguments = [Path("managed") / ledger.name, ledger.resolve()]
        working_directories = [directory, directory / "other-cwd"]

    initialized = _run_od09_cli(
        "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
    )
    assert initialized.returncode == 0, initialized.stderr
    history = _candidate_history_bytes()
    call_specs = [
        (_candidate_cli_args(env.acceptance, ledger_argument, checkpoint), cwd)
        for ledger_argument, cwd in zip(ledger_arguments, working_directories, strict=True)
    ]

    results = _run_concurrent_candidate_cli(tmp_path, call_specs)

    _assert_single_candidate_registration(results, ledger=ledger, checkpoint=checkpoint, history=history)
    assert ledger.with_name(ledger.name + ".lock").exists()


@pytest.mark.process_rpc
def test_register_candidate_symlink_alias_and_checkpoint_use_resolved_paths(tmp_path):
    """ledger 與檢查點的符號連結別名一律拒收，原始檔案保持不變。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "symlinked"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli(
        "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
    )
    assert initialized.returncode == 0, initialized.stderr

    ledger_alias = directory / "candidate_longrun_starts.alias.ndjson"
    try:
        ledger_alias.symlink_to(ledger)
    except OSError as exc:
        pytest.skip(f"執行環境不允許建立符號連結：{exc}")

    ledger_before = ledger.read_bytes()
    ledger_inode_before = ledger.stat().st_ino
    checkpoint_before = checkpoint.read_bytes()
    checkpoint_inode_before = checkpoint.stat().st_ino
    rejected_ledger_alias = _run_od09_cli(
        *_candidate_cli_args(env.acceptance, ledger_alias, checkpoint, run_id="ledger-symlink-run")
    )
    assert rejected_ledger_alias.returncode == 2
    assert "連結" in rejected_ledger_alias.stderr or "一般檔案" in rejected_ledger_alias.stderr
    assert ledger.read_bytes() == ledger_before
    assert ledger.stat().st_ino == ledger_inode_before
    assert checkpoint.read_bytes() == checkpoint_before
    assert checkpoint.stat().st_ino == checkpoint_inode_before
    assert ledger_alias.is_symlink()
    assert not Path(str(ledger_alias) + ".lock").exists()

    checkpoint_alias = directory / "candidate_longrun_starts.alias.od09-checkpoint.json"
    try:
        checkpoint_alias.symlink_to(checkpoint)
    except OSError as exc:
        pytest.skip(f"執行環境不允許建立符號連結：{exc}")
    rejected_checkpoint_alias = _run_od09_cli(
        *_candidate_cli_args(
            env.acceptance, ledger, checkpoint_alias, run_id="checkpoint-symlink-run"
        )
    )
    assert rejected_checkpoint_alias.returncode == 2
    assert "連結" in rejected_checkpoint_alias.stderr or "一般檔案" in rejected_checkpoint_alias.stderr
    assert checkpoint_alias.is_symlink()
    assert ledger.read_bytes() == ledger_before
    assert ledger.stat().st_ino == ledger_inode_before
    assert checkpoint.read_bytes() == checkpoint_before
    assert checkpoint.stat().st_ino == checkpoint_inode_before


@pytest.mark.process_rpc
def test_lock_symlink_to_other_ledger_checkpoint_is_rejected_during_two_ledger_interleaving(tmp_path):
    """兩個子程序交錯時，B 的 lock symlink 不得別名到 A 的合法檢查點。"""
    import time

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "two-ledgers-symlink-lock"
    directory.mkdir()
    ledger_a = directory / "a.ndjson"
    checkpoint_a = directory / "a.od09-checkpoint.json"
    ledger_b = directory / "b.ndjson"
    checkpoint_b = directory / "b.od09-checkpoint.json"
    for ledger, checkpoint in ((ledger_a, checkpoint_a), (ledger_b, checkpoint_b)):
        initialized = _run_od09_cli(
            "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
        )
        assert initialized.returncode == 0, initialized.stderr

    lock_b = ledger_b.with_name(ledger_b.name + ".lock")
    lock_b.unlink()
    try:
        lock_b.symlink_to(checkpoint_a)
    except OSError as exc:
        pytest.skip(f"執行環境不允許建立符號連結：{exc}")

    before = {
        ledger_a: (ledger_a.read_bytes(), ledger_a.stat().st_ino),
        ledger_b: (ledger_b.read_bytes(), ledger_b.stat().st_ino),
        checkpoint_a: (checkpoint_a.read_bytes(), checkpoint_a.stat().st_ino),
    }
    events = tmp_path / "r6-lock-symlink-events"
    events.mkdir()
    start = events / "go"
    script = textwrap.dedent("""
        import json
        import sys
        import time
        from pathlib import Path
        from realhw.acceptance import od09_freeze

        role, events_name, acceptance_name, ledger_name, checkpoint_name = sys.argv[1:]
        events = Path(events_name)
        (events / (role + "-ready")).write_bytes(b"ready")
        deadline = time.monotonic() + 30
        while not (events / "go").exists():
            if time.monotonic() >= deadline:
                raise TimeoutError("go-file 屏障逾時")
            time.sleep(0.01)
        run_id = "s24-win-rc1-20261121" if role == "A" else "r6-b-symlink-run"
        try:
            od09_freeze.register_candidate_start(
                Path(acceptance_name), item_id="S1B-L3-MIXED-48H-WINDOWS", platform="windows",
                run_id=run_id, started_at="2026-11-22T12:34:56+00:00",
                ledger_path=Path(ledger_name), checkpoint_file=Path(checkpoint_name),
            )
            result = {"ok": True}
        except Exception as exc:
            result = {"ok": False, "error": str(exc)}
        print(json.dumps(result, sort_keys=True))
    """)
    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (os.pathsep + existing_pythonpath if existing_pythonpath else "")
    specs = [
        ("A", ledger_a, checkpoint_a),
        ("B", ledger_b, checkpoint_b),
    ]
    processes = [
        subprocess.Popen(
            [sys.executable, "-c", script, role, str(events), str(env.acceptance), str(ledger), str(checkpoint)],
            cwd=ROOT, env=child_env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        for role, ledger, checkpoint in specs
    ]
    try:
        deadline = time.monotonic() + 30
        while not all((events / f"{role}-ready").exists() for role, _, _ in specs):
            if time.monotonic() >= deadline or any(process.poll() is not None for process in processes):
                raise AssertionError("兩個 ledger 子程序未到達 go-file 屏障")
            time.sleep(0.01)
        start.write_bytes(b"go")
        results = []
        for process in processes:
            stdout, stderr = process.communicate(timeout=60)
            assert process.returncode == 0, stderr
            results.append(json.loads(stdout.strip().splitlines()[-1]))
    finally:
        for process in processes:
            if process.poll() is None:
                process.kill()
                process.communicate()

    assert not [result for result in results if result["ok"]]
    assert "鎖檔" in results[1]["error"] or "連結" in results[1]["error"]
    for path, (raw, inode) in before.items():
        assert path.read_bytes() == raw
        assert path.stat().st_ino == inode


@pytest.mark.process_rpc
def test_lock_hardlink_to_other_ledger_checkpoint_is_rejected(tmp_path):
    """B 的 lock 若與 A 的 checkpoint 是硬連結，跨平台都必須拒收。"""
    import os

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "two-ledgers-hardlink-lock"
    directory.mkdir()
    ledger_a = directory / "a.ndjson"
    checkpoint_a = directory / "a.od09-checkpoint.json"
    ledger_b = directory / "b.ndjson"
    checkpoint_b = directory / "b.od09-checkpoint.json"
    for ledger, checkpoint in ((ledger_a, checkpoint_a), (ledger_b, checkpoint_b)):
        initialized = _run_od09_cli(
            "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
        )
        assert initialized.returncode == 0, initialized.stderr
    lock_b = ledger_b.with_name(ledger_b.name + ".lock")
    lock_b.unlink()
    os.link(checkpoint_a, lock_b)

    before = {
        ledger_a: (ledger_a.read_bytes(), ledger_a.stat().st_ino),
        ledger_b: (ledger_b.read_bytes(), ledger_b.stat().st_ino),
        checkpoint_a: (checkpoint_a.read_bytes(), checkpoint_a.stat().st_ino),
    }
    result = _run_od09_cli(*_candidate_cli_args(env.acceptance, ledger_b, checkpoint_b, run_id="r6-hardlink-run"))
    assert result.returncode == 2
    assert "硬連結" in result.stderr or "鎖檔" in result.stderr
    for path, (raw, inode) in before.items():
        assert path.read_bytes() == raw
        assert path.stat().st_ino == inode


@pytest.mark.process_rpc
def test_lock_replacement_while_second_call_waits_fails_closed(tmp_path):
    """等待舊鎖 inode 的呼叫必須在鎖檔路徑遭替換後拒收。"""
    import time

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "lock-replacement"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli("init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint)
    assert initialized.returncode == 0, initialized.stderr
    lock = ledger.with_name(ledger.name + ".lock")
    ledger_before = ledger.read_bytes()
    checkpoint_before = checkpoint.read_bytes()
    ledger_inode_before = ledger.stat().st_ino
    checkpoint_inode_before = checkpoint.stat().st_ino
    events = tmp_path / "r6-lock-replacement-events"
    events.mkdir()
    replacement = directory / "replacement.lock"
    replacement.write_bytes(b"replacement inode")
    script = textwrap.dedent("""
        import json
        import os
        import sys
        import time
        from pathlib import Path
        from realhw.acceptance import od09_freeze

        role, events_name, acceptance_name, ledger_name, checkpoint_name = sys.argv[1:]
        events = Path(events_name)
        ledger = Path(ledger_name)
        checkpoint = Path(checkpoint_name)
        lock = ledger.with_name(ledger.name + ".lock")

        def wait_file(name):
            deadline = time.monotonic() + 30
            while not (events / name).exists():
                if time.monotonic() >= deadline:
                    raise TimeoutError("go-file 屏障逾時：" + name)
                time.sleep(0.01)

        original_read = od09_freeze.read_candidate_ledger
        if role == "first":
            def held_after_read(*args, **kwargs):
                rows = original_read(*args, **kwargs)
                (events / "first-holding").write_bytes(b"held")
                wait_file("release-first")
                return rows
            od09_freeze.read_candidate_ledger = held_after_read
        else:
            original_os_open = os.open
            original_path_open = Path.open
            def observed_os_open(path, *args, **kwargs):
                fd = original_os_open(path, *args, **kwargs)
                if Path(path) == lock:
                    (events / "second-opened").write_bytes(b"opened")
                return fd
            def observed_path_open(path, *args, **kwargs):
                handle = original_path_open(path, *args, **kwargs)
                if path == lock:
                    (events / "second-opened").write_bytes(b"opened")
                return handle
            os.open = observed_os_open
            Path.open = observed_path_open

        wait_file("go-" + role)
        try:
            od09_freeze.register_candidate_start(
                Path(acceptance_name), item_id="S1B-L3-MIXED-48H-WINDOWS", platform="windows",
                run_id="r6-shared-run", started_at="2026-11-22T12:34:56+00:00",
                ledger_path=ledger, checkpoint_file=checkpoint,
            )
            result = {"ok": True}
        except Exception as exc:
            result = {"ok": False, "error": str(exc)}
        print(json.dumps(result, sort_keys=True))
    """)
    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (os.pathsep + existing_pythonpath if existing_pythonpath else "")

    def launch(role):
        return subprocess.Popen(
            [sys.executable, "-c", script, role, str(events), str(env.acceptance), str(ledger), str(checkpoint)],
            cwd=ROOT, env=child_env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )

    first = launch("first")
    second = None
    replaced = False
    replace_error = None
    try:
        (events / "go-first").write_bytes(b"go")
        deadline = time.monotonic() + 30
        while not (events / "first-holding").exists():
            if time.monotonic() >= deadline or first.poll() is not None:
                raise AssertionError("第一個呼叫未取得鎖並到達持鎖屏障")
            time.sleep(0.01)
        second = launch("second")
        (events / "go-second").write_bytes(b"go")
        deadline = time.monotonic() + 30
        while not (events / "second-opened").exists():
            if time.monotonic() >= deadline or second.poll() is not None:
                raise AssertionError("第二個呼叫未開啟舊鎖 inode")
            time.sleep(0.01)
        try:
            os.replace(replacement, lock)
            replaced = True
        except OSError as exc:
            replace_error = exc
        (events / "release-first").write_bytes(b"release")
        outputs = []
        for process in (first, second):
            stdout, stderr = process.communicate(timeout=60)
            assert process.returncode == 0, stderr
            outputs.append(json.loads(stdout.strip().splitlines()[-1]))
    finally:
        (events / "release-first").write_bytes(b"release")
        for process in (first, second):
            if process is not None and process.poll() is None:
                process.kill()
                process.communicate()

    successes = [result for result in outputs if result["ok"]]
    assert len(successes) <= 1
    if replaced:
        assert not successes
        assert any("鎖檔" in result.get("error", "") for result in outputs)
    else:
        assert isinstance(replace_error, OSError)
    assert ledger.stat().st_ino == ledger_inode_before
    if replaced:
        # 鎖檔路徑已被替換：兩個呼叫都必須拒收，帳本與檢查點的 bytes 與 inode 都不變。
        assert checkpoint.stat().st_ino == checkpoint_inode_before
        assert ledger.read_bytes() == ledger_before
        assert checkpoint.read_bytes() == checkpoint_before
    else:
        # 能力條件（例如 Windows）：開啟中的鎖檔無法被替換，原鎖仍然有效。第一個登記照常成功，
        # 並以原子方式更新檢查點；第二個相同 run_id 的呼叫取鎖後必須因重複而拒收。
        assert len(successes) == 1
        assert any("run_id" in result.get("error", "") or "重複" in result.get("error", "")
                   for result in outputs if not result["ok"])
        ledger_after = ledger.read_bytes()
        assert ledger_after.startswith(ledger_before)
        rows = [json.loads(line) for line in ledger_after.decode("utf-8").split("\n") if line]
        assert [row["run_id"] for row in rows].count("r6-shared-run") == 1
        assert len(rows) == len([line for line in ledger_before.split(b"\n") if line]) + 1
        checkpoint_doc = json.loads(checkpoint.read_bytes())
        assert checkpoint_doc["sha256"] == hashlib.sha256(ledger_after).hexdigest()
        assert checkpoint_doc["records"] == len(rows)


@pytest.mark.process_rpc
@pytest.mark.parametrize("replaced_path", ["ledger", "checkpoint"])
def test_registration_rejects_file_replaced_after_lock_before_read(tmp_path, monkeypatch, replaced_path):
    """取得鎖後，讀取前換掉帳本或檢查點 inode 必須拒收。"""
    import os

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / f"post-lock-replacement-{replaced_path}"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli("init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint)
    assert initialized.returncode == 0, initialized.stderr
    ledger_before = ledger.read_bytes()
    checkpoint_before = checkpoint.read_bytes()
    ledger_inode_before = ledger.stat().st_ino
    checkpoint_inode_before = checkpoint.stat().st_ino
    od09 = _od09()

    if replaced_path == "ledger":
        original_read = od09.read_candidate_ledger

        def replace_ledger_before_read(*args, **kwargs):
            replacement = directory / "replacement.ndjson"
            replacement.write_bytes(ledger_before)
            os.replace(replacement, ledger)
            return original_read(*args, **kwargs)

        monkeypatch.setattr(od09, "read_candidate_ledger", replace_ledger_before_read)
    else:
        original_read_checkpoint = od09.read_candidate_checkpoint

        def replace_checkpoint_before_read(*args, **kwargs):
            replacement = directory / "replacement.od09-checkpoint.json"
            replacement.write_bytes(checkpoint_before)
            os.replace(replacement, checkpoint)
            return original_read_checkpoint(*args, **kwargs)

        monkeypatch.setattr(od09, "read_candidate_checkpoint", replace_checkpoint_before_read)

    with pytest.raises(ValueError, match="身分|變更|替換"):
        od09.register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id=f"r6-post-lock-{replaced_path}",
            started_at="2026-11-22T12:34:56+00:00",
            ledger_path=ledger,
            checkpoint_file=checkpoint,
        )

    if replaced_path == "ledger":
        assert ledger.read_bytes() == ledger_before
        assert ledger.stat().st_ino != ledger_inode_before
        assert checkpoint.read_bytes() == checkpoint_before
        assert checkpoint.stat().st_ino == checkpoint_inode_before
    else:
        assert ledger.read_bytes() == ledger_before
        assert ledger.stat().st_ino == ledger_inode_before
        assert checkpoint.read_bytes() == checkpoint_before
        assert checkpoint.stat().st_ino != checkpoint_inode_before


@pytest.mark.process_rpc
def test_init_rejects_symlinked_parent_directory(tmp_path):
    """帳本與檢查點的父目錄路徑含符號連結時，不得寫入目標目錄。"""
    actual = tmp_path / "actual-directory"
    actual.mkdir()
    alias = tmp_path / "linked-directory"
    try:
        alias.symlink_to(actual, target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"執行環境不允許建立目錄符號連結：{exc}")

    ledger = alias / "candidate_longrun_starts.ndjson"
    checkpoint = alias / "candidate_longrun_starts.od09-checkpoint.json"
    result = _run_od09_cli("init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint)
    assert result.returncode == 2
    assert "連結" in result.stderr or "路徑" in result.stderr
    assert not (actual / ledger.name).exists()
    assert not (actual / checkpoint.name).exists()


@pytest.mark.process_rpc
def test_init_rejects_symlink_component_before_parent_traversal(tmp_path):
    """正規化前先檢查路徑元件，不能讓 link/.. 消去連結證據。"""
    actual = tmp_path / "actual-directory"
    (actual / "nested").mkdir(parents=True)
    alias = tmp_path / "linked-directory"
    try:
        alias.symlink_to(actual / "nested", target_is_directory=True)
    except OSError as exc:
        pytest.skip(f"執行環境不允許建立目錄符號連結：{exc}")

    ledger = alias / ".." / "candidate_longrun_starts.ndjson"
    checkpoint = alias / ".." / "candidate_longrun_starts.od09-checkpoint.json"
    result = _run_od09_cli("init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint)

    assert result.returncode == 2
    assert "連結" in result.stderr or "路徑" in result.stderr
    assert not (actual / ledger.name).exists()
    assert not (tmp_path / ledger.name).exists()
    assert not (actual / checkpoint.name).exists()
    assert not (tmp_path / checkpoint.name).exists()


@pytest.mark.process_rpc
def test_registration_rejects_parent_directory_replacement_after_lock(tmp_path, monkeypatch):
    """取鎖後替換父目錄 inode 時，交易必須在讀取前拒收。"""
    import os

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "parent-replacement"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli("init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint)
    assert initialized.returncode == 0, initialized.stderr
    ledger_before = ledger.read_bytes()
    checkpoint_before = checkpoint.read_bytes()
    old_directory = directory.with_name("parent-replacement-old")
    original_read = _od09().read_candidate_ledger
    replaced = {"done": False, "error": None}

    def replace_parent_before_read(*args, **kwargs):
        if not replaced["done"] and replaced["error"] is None:
            try:
                os.replace(directory, old_directory)
            except OSError as exc:
                # 能力條件（例如 Windows）：鎖檔開啟時無法替換父目錄，這個替換手法無法發生。
                replaced["error"] = exc
            else:
                directory.mkdir()
                (directory / ledger.name).write_bytes(ledger_before)
                (directory / checkpoint.name).write_bytes(checkpoint_before)
                (directory / (ledger.name + ".lock")).write_bytes(b"replacement lock")
                replaced["done"] = True
        return original_read(*args, **kwargs)

    monkeypatch.setattr(_od09(), "read_candidate_ledger", replace_parent_before_read)
    result = None
    rejected = None
    try:
        result = _od09().register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="r6-parent-replaced",
            started_at="2026-11-22T12:34:56+00:00",
            ledger_path=ledger,
            checkpoint_file=checkpoint,
        )
    except ValueError as exc:
        rejected = exc
    if replaced["done"]:
        # 父目錄已在取鎖後被替換：必須在讀取前拒收，替換後的檔案不得被改動。
        assert rejected is not None and re.search("目錄|身分|變更|替換", str(rejected)), rejected
        assert (directory / ledger.name).read_bytes() == ledger_before
        assert (directory / checkpoint.name).read_bytes() == checkpoint_before
    else:
        # 替換本身失敗時，原目錄與鎖仍然有效，登記必須照常成功，且帳本與檢查點一致。
        assert isinstance(replaced["error"], OSError)
        assert rejected is None, rejected
        ledger_after = ledger.read_bytes()
        assert ledger_after.startswith(ledger_before)
        rows = [json.loads(line) for line in ledger_after.decode("utf-8").split("\n") if line]
        assert len(rows) == len([line for line in ledger_before.split(b"\n") if line]) + 1
        assert rows[-1]["run_id"] == "r6-parent-replaced"
        checkpoint_doc = json.loads(checkpoint.read_bytes())
        assert checkpoint_doc["sha256"] == hashlib.sha256(ledger_after).hexdigest()
        assert checkpoint_doc["records"] == len(rows)
        assert result["ledger_checkpoint"] == {"sha256": checkpoint_doc["sha256"], "records": checkpoint_doc["records"]}


@pytest.mark.process_rpc
@pytest.mark.parametrize("temp_attack", ["symlink", "hardlink", "replacement"])
def test_checkpoint_temp_alias_or_replacement_is_rejected_before_replace(tmp_path, monkeypatch, temp_attack):
    """檢查點 tmp 出現連結或 inode 替換時，原檢查點不得被取代。"""
    import os

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / f"checkpoint-temp-{temp_attack}"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli("init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint)
    assert initialized.returncode == 0, initialized.stderr
    ledger_before = ledger.read_bytes()
    checkpoint_before = checkpoint.read_bytes()
    checkpoint_inode_before = checkpoint.stat().st_ino
    od09 = _od09()
    original_create_temp = od09._write_checkpoint_temp

    def mutate_temp_before_replace(checkpoint_path, raw):
        temp_path, snapshot = original_create_temp(checkpoint_path, raw)
        if temp_attack == "symlink":
            temp_path.unlink()
            try:
                temp_path.symlink_to(checkpoint)
            except OSError as exc:
                pytest.skip(f"執行環境不允許建立符號連結：{exc}")
        elif temp_attack == "hardlink":
            os.link(temp_path, temp_path.with_name("attacker.tmp"))
        else:
            replacement = temp_path.with_name("attacker.tmp")
            replacement.write_bytes(raw + b"attacker")
            os.replace(replacement, temp_path)
        return temp_path, snapshot

    monkeypatch.setattr(od09, "_write_checkpoint_temp", mutate_temp_before_replace)
    with pytest.raises(ValueError, match="硬連結|連結|身分|變更"):
        od09.register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id=f"r6-temp-{temp_attack}",
            started_at="2026-11-22T12:34:56+00:00",
            ledger_path=ledger,
            checkpoint_file=checkpoint,
        )

    assert ledger.read_bytes() != ledger_before
    assert checkpoint.read_bytes() == checkpoint_before
    assert checkpoint.stat().st_ino == checkpoint_inode_before


@pytest.mark.process_rpc
def test_candidate_ledger_hard_links_fail_closed_for_registration_and_consumer(tmp_path):
    """硬連結帳本即使 bytes 與檢查點正確，registration 與 consumer 皆拒收且不寫入。"""
    import os

    from tools.stage3 import od09_consume
    from tools.stage3.reason_codes import HarnessError

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    ledger = tmp_path / "hardlink" / "candidate_longrun_starts.ndjson"
    checkpoint = tmp_path / "hardlink" / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli(
        "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
    )
    assert initialized.returncode == 0, initialized.stderr
    os.link(ledger, ledger.with_name("candidate_longrun_starts.hardlink.ndjson"))
    ledger_before = ledger.read_bytes()
    checkpoint_before = checkpoint.read_bytes()

    with pytest.raises(ValueError):
        _od09().register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="hardlink-registration",
            started_at="2026-11-22T12:34:56+00:00",
            ledger_path=ledger,
            checkpoint_file=checkpoint,
        )
    assert ledger.read_bytes() == ledger_before
    assert checkpoint.read_bytes() == checkpoint_before

    with pytest.raises(HarnessError) as exc_info:
        od09_consume.earliest_candidate_start(
            {"entries": []}, ledger_path=ledger, checkpoint_file=checkpoint
        )
    assert exc_info.value.code == "HARNESS_EVIDENCE_INGEST_INVALID"
    assert ledger.read_bytes() == ledger_before
    assert checkpoint.read_bytes() == checkpoint_before


@pytest.mark.memory_only
@pytest.mark.parametrize("collision", ["ledger", "lock", "temporary"])
def test_init_candidate_ledger_rejects_checkpoint_path_collisions_before_writes(tmp_path, collision):
    """初始化在建立 sidecar 鎖或複製歷史前拒收帳本及暫存路徑碰撞。"""
    directory = tmp_path / collision
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    if collision == "ledger":
        checkpoint = ledger
    elif collision == "lock":
        checkpoint = ledger.with_name(ledger.name + ".lock")
    else:
        checkpoint = directory / ".candidate_longrun_starts.od09-checkpoint.json.r4.tmp"
    before = _flat_directory_bytes(directory)

    with pytest.raises(ValueError):
        _od09().init_candidate_ledger(ledger, checkpoint)

    assert _flat_directory_bytes(directory) == before
    assert not ledger.exists()
    assert not checkpoint.exists()


@pytest.mark.memory_only
@pytest.mark.parametrize("collision", ["ledger", "lock", "temporary"])
def test_register_candidate_rejects_checkpoint_path_collisions_without_writes(tmp_path, collision):
    """registration 在取得鎖前拒收檢查點與帳本、鎖檔及暫存檔名碰撞。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / collision
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    history = _candidate_history_bytes()
    ledger.write_bytes(history)
    if collision == "ledger":
        checkpoint = ledger
    elif collision == "lock":
        checkpoint = ledger.with_name(ledger.name + ".lock")
        checkpoint.write_bytes(_checkpoint_bytes_for(ledger, history))
    else:
        checkpoint = directory / ".candidate_longrun_starts.od09-checkpoint.json.r4.tmp"
        checkpoint.write_bytes(_checkpoint_bytes_for(ledger, history))
    before = _flat_directory_bytes(directory)

    with pytest.raises(ValueError):
        _od09().register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="r4-collision",
            started_at="2026-11-22T12:34:56+00:00",
            ledger_path=ledger,
            checkpoint_file=checkpoint,
        )

    assert ledger.read_bytes() == history
    assert _flat_directory_bytes(directory) == before


@pytest.mark.memory_only
def test_init_checkpoint_case_alias_of_lock_matches_filesystem_capability(tmp_path):
    """大小寫別名只在檔案系統不分大小寫時視為 sidecar 鎖碰撞。"""
    directory = tmp_path / "case-alias"
    directory.mkdir()
    probe = directory / "CaseProbe"
    probe.write_bytes(b"probe")
    insensitive = probe.with_name("caseprobe").exists() and os.path.samefile(
        probe, probe.with_name("caseprobe")
    )
    probe.unlink()

    ledger = directory / "candidate_longrun_starts.ndjson"
    lock = ledger.with_name(ledger.name + ".lock")
    checkpoint = (
        lock.with_name(lock.name.swapcase())
        if insensitive
        else directory / "candidate.OD09-CHECKPOINT.JSON"
    )
    before = _flat_directory_bytes(directory)

    if insensitive:
        with pytest.raises(ValueError):
            _od09().init_candidate_ledger(ledger, checkpoint)
        assert _flat_directory_bytes(directory) == before
        assert not ledger.exists()
        assert not checkpoint.exists()
    else:
        initialized = _od09().init_candidate_ledger(ledger, checkpoint)
        assert initialized["ledger_checkpoint"] == {
            "sha256": _LEGACY_CANDIDATE_HISTORY_SHA256,
            "records": 2,
        }
        assert checkpoint.exists()
        assert lock.exists()
        assert not os.path.samefile(checkpoint, lock)


@pytest.mark.memory_only
def test_register_candidate_checkpoint_hardlink_to_lock_fails_without_writes(tmp_path):
    """與 sidecar 鎖互為硬連結的檢查點須在追加前拒收。"""
    import os

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "hardlink"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    history = _candidate_history_bytes()
    ledger.write_bytes(history)
    lock = ledger.with_name(ledger.name + ".lock")
    lock.write_bytes(_checkpoint_bytes_for(ledger, history))
    checkpoint = directory / "checkpoint-hardlink.od09-checkpoint.json"
    os.link(lock, checkpoint)
    before = _flat_directory_bytes(directory)

    with pytest.raises(ValueError):
        _od09().register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="r4-hardlink-collision",
            started_at="2026-11-22T12:34:56+00:00",
            ledger_path=ledger,
            checkpoint_file=checkpoint,
        )

    assert ledger.read_bytes() == history
    assert _flat_directory_bytes(directory) == before


@pytest.mark.memory_only
def test_register_candidate_checkpoint_symlink_to_lock_fails_without_writes(tmp_path):
    """指向 sidecar 鎖的檢查點符號連結依能力建立，成功建立後必須拒收。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "symlink"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    history = _candidate_history_bytes()
    ledger.write_bytes(history)
    lock = ledger.with_name(ledger.name + ".lock")
    lock.write_bytes(_checkpoint_bytes_for(ledger, history))
    checkpoint = directory / "checkpoint-symlink.od09-checkpoint.json"
    try:
        checkpoint.symlink_to(lock)
    except OSError as exc:
        pytest.skip(f"執行環境不允許建立符號連結：{exc}")
    before = _flat_directory_bytes(directory)

    with pytest.raises(ValueError):
        _od09().register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="r4-symlink-collision",
            started_at="2026-11-22T12:34:56+00:00",
            ledger_path=ledger,
            checkpoint_file=checkpoint,
        )

    assert ledger.read_bytes() == history
    assert _flat_directory_bytes(directory) == before


@pytest.mark.memory_only
@pytest.mark.parametrize("bad_suffix", [".lock", ".ndjson", ".LOCK", ".json"])
def test_init_candidate_ledger_rejects_checkpoint_outside_suffix_namespace(tmp_path, bad_suffix):
    """初始化只接受專用檢查點後綴，並在建立鎖或檔案前拒收。"""
    directory = tmp_path / bad_suffix.removeprefix(".")
    directory.mkdir()
    ledger = directory / "candidate.ndjson"
    checkpoint = directory / f"checkpoint{bad_suffix}"
    before = _flat_directory_bytes(directory)

    with pytest.raises(ValueError, match="checkpoint-file.*後綴"):
        _od09().init_candidate_ledger(ledger, checkpoint)

    assert _flat_directory_bytes(directory) == before
    assert not ledger.exists()
    assert not ledger.with_name(ledger.name + ".lock").exists()


@pytest.mark.memory_only
@pytest.mark.parametrize("bad_suffix", [".lock", ".ndjson", ".LOCK", ".json"])
def test_register_candidate_rejects_checkpoint_outside_suffix_namespace_without_writes(tmp_path, bad_suffix):
    """registration 對無效檢查點後綴在取得鎖、讀寫或替換前拒收。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / bad_suffix.removeprefix(".")
    directory.mkdir()
    ledger = directory / "candidate.ndjson"
    history = _candidate_history_bytes()
    ledger.write_bytes(history)
    if bad_suffix == ".lock":
        checkpoint = ledger.with_name(ledger.name + bad_suffix)
    else:
        checkpoint = directory / f"checkpoint{bad_suffix}"
        checkpoint.write_bytes(_checkpoint_bytes_for(ledger, history))
    before = _flat_directory_bytes(directory)

    with pytest.raises(ValueError, match="checkpoint-file.*後綴"):
        _od09().register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="invalid-checkpoint-suffix",
            started_at=fakes_od09.ts(21, 0),
            ledger_path=ledger,
            checkpoint_file=checkpoint,
        )

    assert _flat_directory_bytes(directory) == before
    assert ledger.read_bytes() == history


@pytest.mark.memory_only
def test_init_candidate_ledger_accepts_casefolded_checkpoint_suffix(tmp_path):
    """專用檢查點後綴以 casefold 比對，大小寫變體仍可初始化。"""
    ledger = tmp_path / "candidate.NDJSON"
    checkpoint = tmp_path / "candidate.OD09-CHECKPOINT.JSON"

    initialized = _od09().init_candidate_ledger(ledger, checkpoint)

    assert initialized["ledger_checkpoint"] == {
        "sha256": _LEGACY_CANDIDATE_HISTORY_SHA256,
        "records": 2,
    }
    assert checkpoint.exists()
    assert ledger.exists()


@pytest.mark.memory_only
def test_init_candidate_ledger_rejects_non_ndjson_ledger_before_lock_or_copy(tmp_path):
    """初始化的帳本路徑必須以 `.ndjson` 結尾，且拒收發生於建立鎖之前。"""
    ledger = tmp_path / "candidate.json"
    checkpoint = tmp_path / "candidate.od09-checkpoint.json"
    before = _flat_directory_bytes(tmp_path)

    with pytest.raises(ValueError, match=r"ledger.*\.ndjson"):
        _od09().init_candidate_ledger(ledger, checkpoint)

    assert _flat_directory_bytes(tmp_path) == before
    assert not ledger.exists()
    assert not Path(str(ledger) + ".lock").exists()


@pytest.mark.memory_only
def test_register_candidate_rejects_non_ndjson_ledger_before_lock_or_append(tmp_path):
    """registration 的帳本路徑必須以 `.ndjson` 結尾，且拒收發生於鎖與追加前。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "bad-ledger"
    directory.mkdir()
    ledger = directory / "candidate.json"
    history = _candidate_history_bytes()
    ledger.write_bytes(history)
    checkpoint = directory / "candidate.od09-checkpoint.json"
    checkpoint.write_bytes(_checkpoint_bytes_for(ledger, history))
    before = _flat_directory_bytes(directory)

    with pytest.raises(ValueError, match=r"ledger.*\.ndjson"):
        _od09().register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="bad-ledger-suffix",
            started_at=fakes_od09.ts(21, 0),
            ledger_path=ledger,
            checkpoint_file=checkpoint,
        )

    assert _flat_directory_bytes(directory) == before


@pytest.mark.memory_only
def test_init_candidate_ledger_rejects_ndjson_alias_to_checkpoint_file(tmp_path):
    """呼叫端的 `.ndjson` 名稱不能藉符號連結指向檢查點命名空間。"""
    target = tmp_path / "target.od09-checkpoint.json"
    target.write_bytes(b"existing checkpoint bytes\n")
    ledger_alias = tmp_path / "candidate.ndjson"
    try:
        ledger_alias.symlink_to(target)
    except OSError as exc:
        pytest.skip(f"執行環境不允許建立符號連結：{exc}")
    checkpoint = tmp_path / "other.od09-checkpoint.json"
    before = _flat_directory_bytes(tmp_path)

    with pytest.raises(ValueError, match=r"ledger.*\.ndjson"):
        _od09().init_candidate_ledger(ledger_alias, checkpoint)

    assert _flat_directory_bytes(tmp_path) == before
    assert ledger_alias.is_symlink()
    assert target.read_bytes() == b"existing checkpoint bytes\n"


@pytest.mark.process_rpc
def test_cross_ledger_checkpoint_cannot_replace_lock_and_legal_ledgers_serialize(tmp_path):
    """A 不得把檢查點指向 B 的鎖；合法的兩帳本配置仍讓 B 的同 ID 併發只成功一次。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "two-ledgers"
    directory.mkdir()
    ledger_a = directory / "a.ndjson"
    checkpoint_a = directory / "a.od09-checkpoint.json"
    ledger_b = directory / "b.ndjson"
    checkpoint_b = directory / "b.od09-checkpoint.json"
    for ledger, checkpoint in ((ledger_a, checkpoint_a), (ledger_b, checkpoint_b)):
        initialized = _run_od09_cli(
            "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
        )
        assert initialized.returncode == 0, initialized.stderr

    history = _candidate_history_bytes()
    lock_b = ledger_b.with_name(ledger_b.name + ".lock")
    lock_b.write_bytes(_checkpoint_bytes_for(ledger_a, ledger_a.read_bytes()))
    lock_bytes_before = lock_b.read_bytes()
    lock_inode_before = lock_b.stat().st_ino
    ledger_a_before = ledger_a.read_bytes()
    checkpoint_a_before = checkpoint_a.read_bytes()
    ledger_b_before = ledger_b.read_bytes()
    checkpoint_b_before = checkpoint_b.read_bytes()

    collision = _run_od09_cli(*_candidate_cli_args(env.acceptance, ledger_a, lock_b))
    assert collision.returncode == 2
    assert "checkpoint-file" in collision.stderr
    assert "後綴" in collision.stderr
    assert ledger_a.read_bytes() == ledger_a_before
    assert checkpoint_a.read_bytes() == checkpoint_a_before
    assert ledger_b.read_bytes() == ledger_b_before
    assert checkpoint_b.read_bytes() == checkpoint_b_before
    assert lock_b.read_bytes() == lock_bytes_before
    assert lock_b.stat().st_ino == lock_inode_before

    barrier = tmp_path / "two-ledger-barrier"
    barrier.mkdir()
    results = _run_concurrent_candidate_cli(
        barrier,
        [
            (_candidate_cli_args(env.acceptance, ledger_b, checkpoint_b, run_id="same-r3-run-id"), tmp_path),
            (_candidate_cli_args(env.acceptance, ledger_b, checkpoint_b, run_id="same-r3-run-id"), tmp_path),
        ],
    )
    _assert_single_candidate_registration(results, ledger=ledger_b, checkpoint=checkpoint_b, history=history)
    assert ledger_a.read_bytes() == ledger_a_before
    assert checkpoint_a.read_bytes() == checkpoint_a_before


@pytest.mark.process_rpc
def test_checkpoint_lock_collision_three_process_interleaving_fails_closed(tmp_path):
    """重現鎖檔被檢查點原子替換後的三程序交錯，並驗證合法路徑仍只登記一次。"""
    import os
    import time

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    collision_dir = tmp_path / "three-way-collision"
    collision_dir.mkdir()
    ledger = collision_dir / "candidate_longrun_starts.ndjson"
    history = _candidate_history_bytes()
    ledger.write_bytes(history)
    lock = ledger.with_name(ledger.name + ".lock")
    lock.write_bytes(_checkpoint_bytes_for(ledger, history))
    checkpoint_before = lock.read_bytes()
    ledger_before = ledger.read_bytes()

    events = tmp_path / "three-way-events"
    events.mkdir()
    script = textwrap.dedent("""
        import contextlib
        import json
        import os
        import sys
        import time
        from pathlib import Path

        from realhw.acceptance import od09_freeze

        role, events_name, acceptance_name, ledger_name, checkpoint_name = sys.argv[1:]
        events = Path(events_name)
        ledger = Path(ledger_name)
        acceptance = Path(acceptance_name)

        def mark(name):
            (events / name).write_bytes(b"ready")

        def wait_for_any(*names):
            deadline = time.monotonic() + 30
            while not any((events / name).exists() for name in names):
                if time.monotonic() >= deadline:
                    raise TimeoutError("跨程序同步屏障逾時")
                time.sleep(0.005)

        original_lock = od09_freeze._ledger_lock
        original_replace = od09_freeze._replace_checkpoint
        original_read = od09_freeze.read_candidate_ledger
        lock_path = ledger.with_name(ledger.name + ".lock")
        preopened = None

        def acquire(handle):
            if os.name == "nt":
                import msvcrt
                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_LOCK, 1)
            else:
                import fcntl
                fcntl.flock(handle.fileno(), fcntl.LOCK_EX)

        def release(handle):
            if os.name == "nt":
                import msvcrt
                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                import fcntl
                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)

        if role == "B":
            preopened = lock_path.open("a+b")
            mark("b-opened-old-inode")
            wait_for_any("a-locked", "a-finished")

            @contextlib.contextmanager
            def held_old_inode(_ledger_path):
                mark("b-attempting-old-lock")
                acquire(preopened)
                try:
                    yield
                finally:
                    release(preopened)

            od09_freeze._ledger_lock = held_old_inode
        elif role == "A":
            @contextlib.contextmanager
            def observed_lock(path):
                with original_lock(path):
                    mark("a-locked")
                    yield

            def observed_replace(*args, **kwargs):
                wait_for_any("b-attempting-old-lock")
                result = original_replace(*args, **kwargs)
                mark("a-replaced-checkpoint-lock")
                return result

            od09_freeze._ledger_lock = observed_lock
            od09_freeze._replace_checkpoint = observed_replace
        elif role == "C":
            @contextlib.contextmanager
            def after_replace_lock(path):
                wait_for_any("a-replaced-checkpoint-lock", "a-finished")
                with original_lock(path):
                    yield

            od09_freeze._ledger_lock = after_replace_lock

        if role in {"B", "C"}:
            def synchronized_read(*args, **kwargs):
                rows = original_read(*args, **kwargs)
                mark("read-" + role)
                wait_for_any("read-B", "read-C")
                return rows

            od09_freeze.read_candidate_ledger = synchronized_read

        if role == "C":
            wait_for_any("a-replaced-checkpoint-lock", "a-finished")

        try:
            result = od09_freeze.register_candidate_start(
                acceptance,
                item_id="S1B-L3-MIXED-48H-WINDOWS",
                platform="windows",
                run_id="first" if role == "A" else "same",
                started_at="2026-11-22T12:34:56+00:00",
                ledger_path=ledger,
                checkpoint_file=Path(checkpoint_name),
            )
            print(json.dumps({"ok": True, "result": result}, sort_keys=True))
        except Exception as exc:
            print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True))
        finally:
            if role == "A":
                mark("a-finished")
            if preopened is not None:
                preopened.close()
    """)
    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (os.pathsep + existing_pythonpath if existing_pythonpath else "")

    def launch(role):
        return subprocess.Popen(
            [
                sys.executable,
                "-c",
                script,
                role,
                str(events),
                str(env.acceptance),
                str(ledger),
                str(lock),
            ],
            cwd=ROOT,
            env=child_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )

    process_b = launch("B")
    deadline = time.monotonic() + 30
    while not (events / "b-opened-old-inode").exists():
        if time.monotonic() >= deadline or process_b.poll() is not None:
            raise AssertionError("第二程序未通過舊鎖 inode 的就緒屏障")
        time.sleep(0.005)
    processes = [process_b, launch("A"), launch("C")]
    try:
        outputs = []
        for process in processes:
            stdout, stderr = process.communicate(timeout=60)
            assert process.returncode == 0, stderr
            outputs.append(json.loads(stdout.strip().splitlines()[-1]))
    finally:
        for process in processes:
            if process.poll() is None:
                process.kill()
                process.communicate()

    assert not [item for item in outputs if item["ok"]]
    assert ledger.read_bytes() == ledger_before
    assert lock.read_bytes() == checkpoint_before
    assert _flat_directory_bytes(collision_dir) == {
        ledger.name: ledger_before,
        lock.name: checkpoint_before,
    }

    legal_dir = tmp_path / "legal-concurrency"
    legal_dir.mkdir()
    legal_ledger = legal_dir / "candidate_longrun_starts.ndjson"
    legal_checkpoint = legal_dir / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli(
        "init-candidate-ledger", "--ledger", legal_ledger, "--checkpoint-file", legal_checkpoint
    )
    assert initialized.returncode == 0, initialized.stderr
    call_specs = [
        (_candidate_cli_args(env.acceptance, legal_ledger, legal_checkpoint), tmp_path),
        (_candidate_cli_args(env.acceptance, legal_ledger, legal_checkpoint), tmp_path),
    ]
    legal_barrier_dir = tmp_path / "legal-barrier"
    legal_barrier_dir.mkdir()
    legal_results = _run_concurrent_candidate_cli(legal_barrier_dir, call_specs)
    _assert_single_candidate_registration(
        legal_results,
        ledger=legal_ledger,
        checkpoint=legal_checkpoint,
        history=history,
    )


@pytest.mark.process_rpc
@pytest.mark.parametrize(
    "replacement_mode",
    ["same-ledger-new-inode", "restore-pre-registration-pair"],
)
def test_registration_rejects_ledger_replaced_while_waiting_for_lock(
    tmp_path, replacement_mode
):
    """等待 sidecar 鎖期間替換帳本或回復帳本／檢查點，登記必須拒收。"""
    import time

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / replacement_mode
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli(
        "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
    )
    assert initialized.returncode == 0, initialized.stderr

    history = _candidate_history_bytes()
    if replacement_mode == "restore-pre-registration-pair":
        before_registration_ledger = ledger.read_bytes()
        before_registration_checkpoint = checkpoint.read_bytes()
        prior = _run_od09_cli(*_candidate_cli_args(
            env.acceptance, ledger, checkpoint, run_id="r7-repeated"
        ))
        assert prior.returncode == 0, prior.stderr
        assert _cli_json(prior)["ledger_checkpoint"]["records"] == 3
        run_id = "r7-repeated"
    else:
        before_registration_ledger = ledger.read_bytes()
        before_registration_checkpoint = checkpoint.read_bytes()
        run_id = "r7-wait-ledger-replacement"

    ledger_before_wait = ledger.read_bytes()
    checkpoint_before_wait = checkpoint.read_bytes()
    ledger_inode_before_wait = ledger.stat().st_ino
    checkpoint_inode_before_wait = checkpoint.stat().st_ino
    lock = ledger.with_name(ledger.name + ".lock")
    events = tmp_path / "wait-lock-events"
    events.mkdir()
    script = textwrap.dedent("""
        import json
        import os
        import sys
        import time
        from pathlib import Path
        from realhw.acceptance import od09_freeze

        acceptance, ledger_name, checkpoint_name, lock_name, event_name, run_id = sys.argv[1:]
        ledger = Path(ledger_name)
        checkpoint = Path(checkpoint_name)
        lock = Path(lock_name)
        events = Path(event_name)
        original_open = os.open

        def observed_open(path, *args, **kwargs):
            descriptor = original_open(path, *args, **kwargs)
            if Path(path) == lock:
                (events / "lock-opened").write_bytes(b"ready")
            return descriptor

        od09_freeze.os.open = observed_open
        try:
            result = od09_freeze.register_candidate_start(
                Path(acceptance), item_id="S1B-L3-MIXED-48H-WINDOWS", platform="windows",
                run_id=run_id, started_at="2026-11-22T12:34:56+00:00",
                ledger_path=ledger, checkpoint_file=checkpoint,
            )
            print(json.dumps({"ok": True, "result": result}, sort_keys=True))
        except Exception as exc:
            print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True))
    """)
    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (
        os.pathsep + existing_pythonpath if existing_pythonpath else ""
    )

    lock_holder_script = textwrap.dedent("""
        import os
        import sys
        import time
        from pathlib import Path

        lock = Path(sys.argv[1])
        events = Path(sys.argv[2])
        handle = lock.open("r+b")
        if os.name == "nt":
            import msvcrt
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_LOCK, 1)
        else:
            import fcntl
            fcntl.flock(handle.fileno(), fcntl.LOCK_EX)
        (events / "lock-held").write_bytes(b"held")
        while not (events / "release-lock").exists():
            time.sleep(0.01)
        if os.name == "nt":
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
        handle.close()
    """)
    holder = subprocess.Popen(
        [sys.executable, "-c", lock_holder_script, str(lock), str(events)],
        cwd=ROOT,
        env=child_env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    process = None
    try:
        deadline = time.monotonic() + 30
        while not (events / "lock-held").exists():
            if time.monotonic() >= deadline or holder.poll() is not None:
                raise AssertionError("外部程序未取得 sidecar 鎖")
            time.sleep(0.01)
        process = subprocess.Popen(
            [
                sys.executable, "-c", script, str(env.acceptance), str(ledger),
                str(checkpoint), str(lock), str(events), run_id,
            ],
            cwd=ROOT,
            env=child_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        deadline = time.monotonic() + 30
        while not (events / "lock-opened").exists():
            if time.monotonic() >= deadline or process.poll() is not None:
                raise AssertionError("子程序未完成等待鎖的就緒屏障")
            time.sleep(0.01)

        replacement_ledger = directory / "replacement.ndjson"
        replacement_ledger.write_bytes(
            before_registration_ledger
            if replacement_mode == "restore-pre-registration-pair"
            else ledger_before_wait
        )
        os.replace(replacement_ledger, ledger)
        if replacement_mode == "restore-pre-registration-pair":
            replacement_checkpoint = directory / "replacement.od09-checkpoint.json"
            replacement_checkpoint.write_bytes(before_registration_checkpoint)
            os.replace(replacement_checkpoint, checkpoint)
    finally:
        (events / "release-lock").write_bytes(b"release")
        if holder.poll() is None:
            holder.communicate(timeout=60)
        if process is not None and process.poll() is None:
            try:
                process.communicate(timeout=60)
            except subprocess.TimeoutExpired:
                process.kill()
                process.communicate()

    assert process is not None
    stdout, stderr = process.communicate(timeout=60)
    assert process.returncode == 0, stderr
    outcome = json.loads(stdout.strip().splitlines()[-1])
    assert outcome["ok"] is False
    assert "ledger" in outcome["error"] or "檢查點" in outcome["error"]

    resulting_ledger = ledger.read_bytes()
    resulting_checkpoint = checkpoint.read_bytes()
    rows = [json.loads(line) for line in resulting_ledger.splitlines() if line]
    assert len(rows) == 2
    assert run_id not in {row["run_id"] for row in rows}
    if replacement_mode == "restore-pre-registration-pair":
        assert resulting_ledger == before_registration_ledger == history
        assert resulting_checkpoint == before_registration_checkpoint
        expected_checkpoint = json.loads(before_registration_checkpoint)
        assert expected_checkpoint["records"] == 2
        assert expected_checkpoint["sha256"] == hashlib.sha256(resulting_ledger).hexdigest()
    else:
        assert resulting_ledger == ledger_before_wait == history
        assert resulting_checkpoint == checkpoint_before_wait
        expected_checkpoint = json.loads(checkpoint_before_wait)
        assert expected_checkpoint["records"] == 2
        assert expected_checkpoint["sha256"] == hashlib.sha256(resulting_ledger).hexdigest()
    assert ledger.stat().st_ino != ledger_inode_before_wait
    if replacement_mode == "restore-pre-registration-pair":
        assert checkpoint.stat().st_ino != checkpoint_inode_before_wait
    else:
        assert checkpoint.stat().st_ino == checkpoint_inode_before_wait


@pytest.mark.process_rpc
def test_registration_distinct_run_ids_advance_checkpoint_sequentially(tmp_path):
    """不同 run_id 依序登記時，兩次回執與檢查點都須沿完整帳本前進。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    ledger = tmp_path / "managed" / "candidate_longrun_starts.ndjson"
    checkpoint = tmp_path / "managed" / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli(
        "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
    )
    assert initialized.returncode == 0, initialized.stderr
    history = _candidate_history_bytes()

    results = []
    for index, run_id in enumerate(("r7-distinct-one", "r7-distinct-two"), start=1):
        result = _run_od09_cli(*_candidate_cli_args(
            env.acceptance, ledger, checkpoint, run_id=run_id
        ))
        assert result.returncode == 0, result.stderr
        response = _cli_json(result)
        assert response["record"]["run_id"] == run_id
        assert response["ledger_checkpoint"]["records"] == index + 2
        results.append(response)

    ledger_bytes = ledger.read_bytes()
    rows = [json.loads(line) for line in ledger_bytes.splitlines() if line]
    checkpoint_doc = json.loads(checkpoint.read_bytes())
    assert ledger_bytes.startswith(history)
    assert len(rows) == 4
    assert [row["run_id"] for row in rows[-2:]] == ["r7-distinct-one", "r7-distinct-two"]
    assert [item["ledger_checkpoint"]["records"] for item in results] == [3, 4]
    assert checkpoint_doc["records"] == 4
    assert checkpoint_doc["sha256"] == hashlib.sha256(ledger_bytes).hexdigest()
    assert results[-1]["ledger_checkpoint"] == {
        "sha256": hashlib.sha256(ledger_bytes).hexdigest(),
        "records": len(rows),
    }


@pytest.mark.process_rpc
def test_registration_accepts_forward_checkpoint_for_distinct_run_id_waiter(tmp_path):
    """等待鎖者須接受前一筆合法登記的連續檢查點前進。"""
    import time

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    ledger = tmp_path / "managed" / "candidate_longrun_starts.ndjson"
    checkpoint = tmp_path / "managed" / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli(
        "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
    )
    assert initialized.returncode == 0, initialized.stderr
    history = _candidate_history_bytes()
    events = tmp_path / "forward-checkpoint-events"
    events.mkdir()
    script = textwrap.dedent("""
        import json
        import os
        import sys
        import time
        from pathlib import Path
        from realhw.acceptance import od09_freeze

        role, acceptance_name, ledger_name, checkpoint_name, events_name = sys.argv[1:]
        ledger = Path(ledger_name)
        checkpoint = Path(checkpoint_name)
        events = Path(events_name)

        def wait_file(name):
            deadline = time.monotonic() + 30
            while not (events / name).exists():
                if time.monotonic() >= deadline:
                    raise TimeoutError("go-file 屏障逾時：" + name)
                time.sleep(0.01)

        if role == "first":
            original_read = od09_freeze.read_candidate_ledger
            def held_after_read(*args, **kwargs):
                rows = original_read(*args, **kwargs)
                (events / "first-holds-lock").write_bytes(b"held")
                wait_file("release-first")
                return rows
            od09_freeze.read_candidate_ledger = held_after_read
        else:
            original_open = os.open
            lock = ledger.with_name(ledger.name + ".lock")
            def observed_open(path, *args, **kwargs):
                descriptor = original_open(path, *args, **kwargs)
                if Path(path) == lock:
                    (events / "second-opened-lock").write_bytes(b"opened")
                return descriptor
            od09_freeze.os.open = observed_open

        wait_file("go-" + role)
        try:
            result = od09_freeze.register_candidate_start(
                Path(acceptance_name), item_id="S1B-L3-MIXED-48H-WINDOWS", platform="windows",
                run_id="r7-forward-" + role, started_at="2026-11-22T12:34:56+00:00",
                ledger_path=ledger, checkpoint_file=checkpoint,
            )
            print(json.dumps({"ok": True, "result": result}, sort_keys=True))
        except Exception as exc:
            print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True))
    """)
    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (
        os.pathsep + existing_pythonpath if existing_pythonpath else ""
    )

    def launch(role):
        return subprocess.Popen(
            [
                sys.executable, "-c", script, role, str(env.acceptance),
                str(ledger), str(checkpoint), str(events),
            ],
            cwd=ROOT,
            env=child_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )

    first = launch("first")
    second = None
    try:
        (events / "go-first").write_bytes(b"go")
        deadline = time.monotonic() + 30
        while not (events / "first-holds-lock").exists():
            if time.monotonic() >= deadline or first.poll() is not None:
                raise AssertionError("第一個登記未到達持鎖屏障")
            time.sleep(0.01)
        second = launch("second")
        (events / "go-second").write_bytes(b"go")
        deadline = time.monotonic() + 30
        while not (events / "second-opened-lock").exists():
            if time.monotonic() >= deadline or second.poll() is not None:
                raise AssertionError("第二個登記未完成等待鎖前快照")
            time.sleep(0.01)
        (events / "release-first").write_bytes(b"release")
        outcomes = []
        for process in (first, second):
            stdout, stderr = process.communicate(timeout=60)
            assert process.returncode == 0, stderr
            outcomes.append(json.loads(stdout.strip().splitlines()[-1]))
    finally:
        (events / "release-first").write_bytes(b"release")
        for process in (first, second):
            if process is not None and process.poll() is None:
                process.kill()
                process.communicate()

    assert [outcome["ok"] for outcome in outcomes] == [True, True]
    first_result, second_result = [outcome["result"] for outcome in outcomes]
    assert first_result["record"]["run_id"] == "r7-forward-first"
    assert second_result["record"]["run_id"] == "r7-forward-second"
    assert first_result["ledger_checkpoint"]["records"] == 3
    assert second_result["ledger_checkpoint"]["records"] == 4
    ledger_bytes = ledger.read_bytes()
    rows = [json.loads(line) for line in ledger_bytes.splitlines() if line]
    checkpoint_doc = json.loads(checkpoint.read_bytes())
    assert ledger_bytes.startswith(history)
    assert len(rows) == 4
    assert [row["run_id"] for row in rows[-2:]] == ["r7-forward-first", "r7-forward-second"]
    assert checkpoint_doc["records"] == 4
    assert checkpoint_doc["sha256"] == hashlib.sha256(ledger_bytes).hexdigest()
    assert second_result["ledger_checkpoint"] == {
        "sha256": hashlib.sha256(ledger_bytes).hexdigest(),
        "records": len(rows),
    }


@pytest.mark.process_rpc
@pytest.mark.parametrize("lock_exists_before_waiter", [True, False])
def test_registration_retries_checkpoint_replaced_before_initial_read(
    tmp_path, lock_exists_before_waiter
):
    """初始快照後先完成另一筆登記時，等待者重讀前進中的檢查點。"""
    import time

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "managed"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    history = _candidate_history_bytes()
    if lock_exists_before_waiter:
        initialized = _run_od09_cli(
            "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
        )
        assert initialized.returncode == 0, initialized.stderr
    else:
        ledger.write_bytes(history)
        checkpoint.write_bytes(_checkpoint_bytes_for(ledger, history))
        assert not ledger.with_name(ledger.name + ".lock").exists()

    events = tmp_path / "checkpoint-read-events"
    events.mkdir()
    script = textwrap.dedent("""
        import json
        import sys
        import time
        from pathlib import Path
        from realhw.acceptance import od09_freeze

        acceptance, ledger_name, checkpoint_name, events_name = sys.argv[1:]
        events = Path(events_name)
        original_capture = od09_freeze.capture_candidate_path_snapshots
        state = {"first_read": True}

        def wait_for_release():
            deadline = time.monotonic() + 30
            while not (events / "continue-read").exists():
                if time.monotonic() >= deadline:
                    raise TimeoutError("檢查點初始讀取屏障逾時")
                time.sleep(0.005)

        def paused_capture(*args, **kwargs):
            snapshots = original_capture(*args, **kwargs)
            if state["first_read"]:
                state["first_read"] = False
                (events / "waiter-snapshotted").write_bytes(b"ready")
                wait_for_release()
            return snapshots

        od09_freeze.capture_candidate_path_snapshots = paused_capture
        try:
            result = od09_freeze.register_candidate_start(
                Path(acceptance), item_id="S1B-L3-MIXED-48H-WINDOWS", platform="windows",
                run_id="r8-waiter-distinct", started_at="2026-11-22T12:34:56+00:00",
                ledger_path=Path(ledger_name), checkpoint_file=Path(checkpoint_name),
            )
            print(json.dumps({"ok": True, "result": result}, sort_keys=True))
        except Exception as exc:
            print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True))
    """)
    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (
        os.pathsep + existing_pythonpath if existing_pythonpath else ""
    )
    waiter = subprocess.Popen(
        [sys.executable, "-c", script, str(env.acceptance), str(ledger), str(checkpoint), str(events)],
        cwd=ROOT,
        env=child_env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        deadline = time.monotonic() + 30
        while not (events / "waiter-snapshotted").exists():
            if time.monotonic() >= deadline or waiter.poll() is not None:
                raise AssertionError("等待者未完成初始身分快照")
            time.sleep(0.005)

        second = _run_od09_cli(*_candidate_cli_args(
            env.acceptance, ledger, checkpoint, run_id="r8-second-distinct"
        ))
        assert second.returncode == 0, second.stderr
        second_result = _cli_json(second)
        assert second_result["ledger_checkpoint"]["records"] == 3
    finally:
        (events / "continue-read").write_bytes(b"continue")
        if waiter.poll() is None:
            stdout, stderr = waiter.communicate(timeout=60)
        else:
            stdout, stderr = waiter.communicate()

    assert waiter.returncode == 0, stderr
    waiter_outcome = json.loads(stdout.strip().splitlines()[-1])
    assert waiter_outcome["ok"] is True, waiter_outcome
    waiter_result = waiter_outcome["result"]
    assert waiter_result["record"]["run_id"] == "r8-waiter-distinct"
    assert waiter_result["ledger_checkpoint"]["records"] == 4
    ledger_bytes = ledger.read_bytes()
    rows = [json.loads(line) for line in ledger_bytes.splitlines() if line]
    checkpoint_doc = json.loads(checkpoint.read_bytes())
    assert ledger_bytes.startswith(history)
    assert len(rows) == 4
    assert [row["run_id"] for row in rows[-2:]] == [
        "r8-second-distinct", "r8-waiter-distinct"
    ]
    assert [row["run_id"] for row in rows].count("r8-second-distinct") == 1
    assert [row["run_id"] for row in rows].count("r8-waiter-distinct") == 1
    assert checkpoint_doc["records"] == len(rows)
    assert checkpoint_doc["sha256"] == hashlib.sha256(ledger_bytes).hexdigest()
    assert waiter_result["ledger_checkpoint"] == {
        "sha256": hashlib.sha256(ledger_bytes).hexdigest(), "records": len(rows)
    }


@pytest.mark.process_rpc
def test_registration_rejects_ledger_inode_replaced_before_initial_checkpoint_read(tmp_path):
    """等待者初始快照後若帳本 inode 改變，必須拒收且不得追加。"""
    import time

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "managed"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    history = _candidate_history_bytes()
    ledger.write_bytes(history)
    checkpoint.write_bytes(_checkpoint_bytes_for(ledger, history))
    checkpoint_before = checkpoint.read_bytes()
    old_ledger_id = (ledger.stat().st_dev, ledger.stat().st_ino)
    events = tmp_path / "ledger-replacement-events"
    events.mkdir()
    script = textwrap.dedent("""
        import json
        import sys
        import time
        from pathlib import Path
        from realhw.acceptance import od09_freeze

        acceptance, ledger_name, checkpoint_name, events_name = sys.argv[1:]
        events = Path(events_name)
        original_capture = od09_freeze.capture_candidate_path_snapshots

        def paused_capture(*args, **kwargs):
            snapshots = original_capture(*args, **kwargs)
            (events / "waiter-snapshotted").write_bytes(b"ready")
            deadline = time.monotonic() + 30
            while not (events / "continue-read").exists():
                if time.monotonic() >= deadline:
                    raise TimeoutError("帳本替換屏障逾時")
                time.sleep(0.005)
            return snapshots

        od09_freeze.capture_candidate_path_snapshots = paused_capture
        try:
            result = od09_freeze.register_candidate_start(
                Path(acceptance), item_id="S1B-L3-MIXED-48H-WINDOWS", platform="windows",
                run_id="r8-replaced-ledger", started_at="2026-11-22T12:34:56+00:00",
                ledger_path=Path(ledger_name), checkpoint_file=Path(checkpoint_name),
            )
            print(json.dumps({"ok": True, "result": result}, sort_keys=True))
        except Exception as exc:
            print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True))
    """)
    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (
        os.pathsep + existing_pythonpath if existing_pythonpath else ""
    )
    waiter = subprocess.Popen(
        [sys.executable, "-c", script, str(env.acceptance), str(ledger), str(checkpoint), str(events)],
        cwd=ROOT,
        env=child_env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    replacement = directory / "replacement.ndjson"
    try:
        deadline = time.monotonic() + 30
        while not (events / "waiter-snapshotted").exists():
            if time.monotonic() >= deadline or waiter.poll() is not None:
                raise AssertionError("等待者未完成初始身分快照")
            time.sleep(0.005)
        replacement.write_bytes(history)
        os.replace(replacement, ledger)
    finally:
        (events / "continue-read").write_bytes(b"continue")
        stdout, stderr = waiter.communicate(timeout=60)

    assert waiter.returncode == 0, stderr
    outcome = json.loads(stdout.strip().splitlines()[-1])
    assert outcome["ok"] is False
    assert "ledger" in outcome["error"]
    assert ledger.read_bytes() == history
    assert checkpoint.read_bytes() == checkpoint_before
    assert (ledger.stat().st_dev, ledger.stat().st_ino) != old_ledger_id


@pytest.mark.process_rpc
def test_registration_same_run_id_checkpoint_window_has_at_most_one_success(tmp_path):
    """相同 run_id 的等待者重讀更新檢查點後仍只能有一筆成功。"""
    import time

    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "managed"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli(
        "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
    )
    assert initialized.returncode == 0, initialized.stderr
    history = _candidate_history_bytes()
    events = tmp_path / "duplicate-run-events"
    events.mkdir()
    script = textwrap.dedent("""
        import json
        import sys
        import time
        from pathlib import Path
        from realhw.acceptance import od09_freeze

        acceptance, ledger_name, checkpoint_name, events_name = sys.argv[1:]
        events = Path(events_name)
        original_capture = od09_freeze.capture_candidate_path_snapshots

        def paused_capture(*args, **kwargs):
            snapshots = original_capture(*args, **kwargs)
            (events / "waiter-snapshotted").write_bytes(b"ready")
            deadline = time.monotonic() + 30
            while not (events / "continue-read").exists():
                if time.monotonic() >= deadline:
                    raise TimeoutError("重複 run_id 屏障逾時")
                time.sleep(0.005)
            return snapshots

        od09_freeze.capture_candidate_path_snapshots = paused_capture
        try:
            result = od09_freeze.register_candidate_start(
                Path(acceptance), item_id="S1B-L3-MIXED-48H-WINDOWS", platform="windows",
                run_id="r8-same-run", started_at="2026-11-22T12:34:56+00:00",
                ledger_path=Path(ledger_name), checkpoint_file=Path(checkpoint_name),
            )
            print(json.dumps({"ok": True, "result": result}, sort_keys=True))
        except Exception as exc:
            print(json.dumps({"ok": False, "error": str(exc)}, sort_keys=True))
    """)
    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (
        os.pathsep + existing_pythonpath if existing_pythonpath else ""
    )
    waiter = subprocess.Popen(
        [sys.executable, "-c", script, str(env.acceptance), str(ledger), str(checkpoint), str(events)],
        cwd=ROOT,
        env=child_env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        deadline = time.monotonic() + 30
        while not (events / "waiter-snapshotted").exists():
            if time.monotonic() >= deadline or waiter.poll() is not None:
                raise AssertionError("等待者未完成初始身分快照")
            time.sleep(0.005)
        second = _run_od09_cli(*_candidate_cli_args(
            env.acceptance, ledger, checkpoint, run_id="r8-same-run"
        ))
        assert second.returncode == 0, second.stderr
    finally:
        (events / "continue-read").write_bytes(b"continue")
        stdout, stderr = waiter.communicate(timeout=60)

    assert waiter.returncode == 0, stderr
    waiter_outcome = json.loads(stdout.strip().splitlines()[-1])
    assert waiter_outcome["ok"] is False
    assert "run_id" in waiter_outcome["error"]
    ledger_bytes = ledger.read_bytes()
    rows = [json.loads(line) for line in ledger_bytes.splitlines() if line]
    checkpoint_doc = json.loads(checkpoint.read_bytes())
    assert ledger_bytes.startswith(history)
    assert len(rows) == 3
    assert [row["run_id"] for row in rows].count("r8-same-run") == 1
    assert _cli_json(second)["ledger_checkpoint"]["records"] == 3
    assert checkpoint_doc["records"] == 3
    assert checkpoint_doc["sha256"] == hashlib.sha256(ledger_bytes).hexdigest()


@pytest.mark.memory_only
def test_checkpoint_read_retries_are_bounded_and_never_append(tmp_path, monkeypatch):
    """檢查點每次讀取前都被原子替換時，到達重取上限後拒收。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "managed"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    history = _candidate_history_bytes()
    ledger.write_bytes(history)
    checkpoint.write_bytes(_checkpoint_bytes_for(ledger, history))
    checkpoint_before = checkpoint.read_bytes()
    od09 = _od09()
    original_read = od09._read_verified_bytes
    replacements = 0

    def replace_before_read(snapshot, *, label):
        nonlocal replacements
        if label == "候選開跑 checkpoint-file":
            replacements += 1
            replacement = directory / f"replacement-{replacements}.od09-checkpoint.json"
            replacement.write_bytes(checkpoint.read_bytes())
            os.replace(replacement, checkpoint)
        return original_read(snapshot, label=label)

    monkeypatch.setattr(od09, "_read_verified_bytes", replace_before_read)
    retry_limit = getattr(od09, "CHECKPOINT_READ_MAX_ATTEMPTS", 8)
    with pytest.raises(ValueError):
        od09.register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="r8-retry-limit",
            started_at=fakes_od09.ts(21, 0),
            ledger_path=ledger,
            checkpoint_file=checkpoint,
        )

    assert replacements == retry_limit
    assert ledger.read_bytes() == history
    assert checkpoint.read_bytes() == checkpoint_before


@pytest.mark.memory_only
def test_consumer_retries_checkpoint_replaced_during_read(tmp_path, monkeypatch):
    """consumer 讀檢查點時遇到合法原子替換，沿用 P2 有界重讀 helper。"""
    env = _new_env(tmp_path / "fixture")
    history = _candidate_history_bytes()
    env.ledger.write_bytes(history)
    checkpoint = tmp_path / "consumer.od09-checkpoint.json"
    checkpoint.write_bytes(_checkpoint_bytes_for(env.ledger, history))
    od09 = _od09()
    original_read = od09._read_verified_bytes
    replaced = False

    def replace_once_before_read(snapshot, *, label):
        nonlocal replaced
        if label == "候選開跑 checkpoint-file" and not replaced:
            replaced = True
            replacement = checkpoint.with_name("replacement.od09-checkpoint.json")
            replacement.write_bytes(checkpoint.read_bytes())
            os.replace(replacement, checkpoint)
        return original_read(snapshot, label=label)

    monkeypatch.setattr(od09, "_read_verified_bytes", replace_once_before_read)
    from tools.stage3 import od09_consume

    earliest = od09_consume.earliest_candidate_start(
        {"entries": []}, ledger_path=env.ledger, checkpoint_file=checkpoint
    )

    assert replaced is True
    assert earliest == "2026-11-21T10:46:00+00:00"
    assert env.ledger.read_bytes() == history


@pytest.mark.process_rpc
def test_registration_same_run_id_concurrent_keeps_one_complete_result(tmp_path):
    """同 run_id 的跨程序競爭最多成功一次，回執筆數與完整帳本一致。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    ledger = tmp_path / "managed" / "candidate_longrun_starts.ndjson"
    checkpoint = tmp_path / "managed" / "candidate_longrun_starts.od09-checkpoint.json"
    initialized = _run_od09_cli(
        "init-candidate-ledger", "--ledger", ledger, "--checkpoint-file", checkpoint
    )
    assert initialized.returncode == 0, initialized.stderr
    history = _candidate_history_bytes()
    barrier = tmp_path / "same-run-barrier"
    barrier.mkdir()
    results = _run_concurrent_candidate_cli(
        barrier,
        [
            (_candidate_cli_args(env.acceptance, ledger, checkpoint, run_id="same-r3-run-id"), tmp_path),
            (_candidate_cli_args(env.acceptance, ledger, checkpoint, run_id="same-r3-run-id"), tmp_path),
        ],
    )
    _assert_single_candidate_registration(
        results, ledger=ledger, checkpoint=checkpoint, history=history
    )
    successful = [result for result in results if result.returncode == 0]
    failed = [result for result in results if result.returncode != 0]
    assert len(successful) == 1
    assert len(failed) == 1
    record = _cli_json(successful[0])["record"]
    expected_ledger = history + (
        json.dumps(record, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
        + b"\n"
    )
    assert ledger.read_bytes() == expected_ledger
    assert record["run_id"] == "same-r3-run-id"
    assert _cli_json(successful[0])["ledger_checkpoint"]["records"] == 3


@pytest.mark.memory_only
def test_registration_retries_windows_checkpoint_sharing_violation(tmp_path, monkeypatch):
    """Windows checkpoint sharing conflict 以有限指數退避重試後可成功更新。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "managed"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    history = _seed_checkpointed_history_at(ledger, checkpoint)
    before_records = len([line for line in history.splitlines() if line.strip()])
    od09 = _od09()
    monkeypatch.setattr(od09, "_is_windows_platform", lambda: True, raising=False)
    monkeypatch.setattr(time, "sleep", lambda _delay: None)
    original_replace = od09.os.replace
    attempts = 0

    def fail_twice_then_replace(source, target):
        nonlocal attempts
        attempts += 1
        if attempts <= 2:
            error = PermissionError(13, "sharing violation")
            error.winerror = 32
            raise error
        return original_replace(source, target)

    monkeypatch.setattr(od09.os, "replace", fail_twice_then_replace)
    result = od09.register_candidate_start(
        env.acceptance,
        item_id="S1B-L3-MIXED-48H-WINDOWS",
        platform="windows",
        run_id="r9-retry-success",
        started_at="2026-11-22T12:34:56+00:00",
        ledger_path=ledger,
        checkpoint_file=checkpoint,
    )

    ledger_bytes = ledger.read_bytes()
    checkpoint_doc = json.loads(checkpoint.read_bytes())
    rows = [json.loads(line) for line in ledger_bytes.splitlines() if line]
    assert attempts == 3
    assert ledger_bytes.startswith(history)
    assert len(rows) == before_records + 1
    assert rows[-1]["run_id"] == "r9-retry-success"
    assert result["ledger_checkpoint"] == {
        "sha256": hashlib.sha256(ledger_bytes).hexdigest(),
        "records": len(rows),
    }
    assert checkpoint_doc["sha256"] == result["ledger_checkpoint"]["sha256"]
    assert checkpoint_doc["records"] == result["ledger_checkpoint"]["records"]


@pytest.mark.memory_only
def test_registration_exhausted_windows_checkpoint_retries_preserves_crash_window(tmp_path, monkeypatch):
    """替換重試耗盡會保留追加列、舊檢查點與明確的崩潰窗口資訊。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "managed"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    history = _seed_checkpointed_history_at(ledger, checkpoint)
    old_checkpoint = checkpoint.read_bytes()
    od09 = _od09()
    monkeypatch.setattr(od09, "_is_windows_platform", lambda: True, raising=False)
    monkeypatch.setattr(time, "sleep", lambda _delay: None)
    attempts = 0

    def always_sharing_violation(_source, _target):
        nonlocal attempts
        attempts += 1
        error = PermissionError(13, "sharing violation")
        error.winerror = 32
        raise error

    monkeypatch.setattr(od09.os, "replace", always_sharing_violation)
    run_id = "r9-retry-exhausted"
    with pytest.raises(ValueError) as error:
        od09.register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id=run_id,
            started_at="2026-11-22T12:34:56+00:00",
            ledger_path=ledger,
            checkpoint_file=checkpoint,
        )

    ledger_bytes = ledger.read_bytes()
    rows = [json.loads(line) for line in ledger_bytes.splitlines() if line]
    new_sha256 = hashlib.sha256(ledger_bytes).hexdigest()
    new_records = len(rows)
    message = str(error.value)
    assert attempts == od09.CHECKPOINT_REPLACE_MAX_ATTEMPTS
    assert ledger_bytes.startswith(history)
    assert rows[-1]["run_id"] == run_id
    assert "帳本已追加並 fsync，但檢查點未更新" in message
    assert f"sha256={new_sha256}" in message
    assert f"records={new_records}" in message
    assert f"run_id={run_id}" in message
    assert "runbook 的崩潰窗口程序" in message
    assert checkpoint.read_bytes() == old_checkpoint
    assert not list(directory.glob("*.tmp"))
    assert not list(directory.glob(".*.tmp"))

    with pytest.raises(ValueError, match="完整帳本 SHA-256 不符"):
        od09.register_candidate_start(
            env.acceptance,
            item_id="S1B-L3-MIXED-48H-WINDOWS",
            platform="windows",
            run_id="r9-after-exhaustion",
            started_at="2026-11-22T13:34:56+00:00",
            ledger_path=ledger,
            checkpoint_file=checkpoint,
        )
    assert ledger.read_bytes() == ledger_bytes
    assert checkpoint.read_bytes() == old_checkpoint


@pytest.mark.process_rpc
def test_registration_retries_while_parent_holds_checkpoint_open(tmp_path):
    """父程序持有檢查點時，以真實 os.replace 結果同步子程序登記。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "managed"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    history = _seed_checkpointed_history_at(ledger, checkpoint)
    conflict_marker = tmp_path / "registration-conflict.json"
    event_log = tmp_path / "registration-replace-events.jsonl"
    held_checkpoint = checkpoint.open("rb")
    process = _spawn_wrapped_registration(
        tmp_path,
        name="registration",
        conflict_marker=conflict_marker,
        event_log=event_log,
        acceptance=env.acceptance,
        ledger=ledger,
        checkpoint=checkpoint,
        run_id="r9-held-checkpoint-handle",
    )
    try:
        _wait_for_marker_or_exit(conflict_marker, process)
    except BaseException:
        held_checkpoint.close()
        if process.poll() is None:
            process.kill()
        process.communicate()
        raise
    held_checkpoint.close()
    stdout, stderr = process.communicate(timeout=120)

    assert process.returncode == 0, stderr
    events = _read_replace_events(event_log)
    _assert_replace_wrapper_platform_result(conflict_marker, events)
    ledger_bytes = ledger.read_bytes()
    checkpoint_doc = json.loads(checkpoint.read_bytes())
    rows = [json.loads(line) for line in ledger_bytes.splitlines() if line]
    response = _cli_json(subprocess.CompletedProcess(process.args, process.returncode, stdout, stderr))
    record = response["record"]
    expected_ledger = history + (
        json.dumps(record, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
        + b"\n"
    )
    assert ledger_bytes.startswith(history)
    assert ledger_bytes == expected_ledger
    assert len(rows) == 3
    assert [row["run_id"] for row in rows].count("r9-held-checkpoint-handle") == 1
    assert checkpoint_doc["ledger_path"] == str(ledger.resolve())
    assert checkpoint_doc["sha256"] == hashlib.sha256(ledger_bytes).hexdigest()
    assert checkpoint_doc["records"] == len(rows)
    assert response["ledger_checkpoint"] == {
        "sha256": checkpoint_doc["sha256"],
        "records": checkpoint_doc["records"],
    }


@pytest.mark.process_rpc
def test_consumer_checkpoint_read_interleaves_with_completed_registration(tmp_path):
    """consumer 持有 checkpoint read handle 時登記替換，讀值保持完整且可核對舊帳本。"""
    env = _new_env(tmp_path / "fixture")
    _freeze(env)
    directory = tmp_path / "managed"
    directory.mkdir()
    ledger = directory / "candidate_longrun_starts.ndjson"
    checkpoint = directory / "candidate_longrun_starts.od09-checkpoint.json"
    history = _seed_checkpointed_history_at(ledger, checkpoint)
    old_checkpoint = checkpoint.read_bytes()
    consumer_open = tmp_path / "consumer-open"
    consumer_go = tmp_path / "consumer-go"
    consumer_capture_dir = tmp_path / "consumer-checkpoint-reads"
    consumer_capture_dir.mkdir()
    registration_done = tmp_path / "registration-done"
    conflict_marker = tmp_path / "consumer-registration-conflict.json"
    event_log = tmp_path / "consumer-registration-replace-events.jsonl"
    consumer_script = textwrap.dedent("""
        import json
        import os
        import sys
        import time
        from pathlib import Path
        from realhw.acceptance import od09_freeze
        from tools.stage3 import od09_consume

        ledger = Path(sys.argv[1])
        checkpoint = Path(sys.argv[2])
        open_marker = Path(sys.argv[3])
        go_file = Path(sys.argv[4])
        capture_dir = Path(sys.argv[5])
        registration_done = Path(sys.argv[6])
        original_fdopen = os.fdopen
        original_verified_read = od09_freeze._read_verified_bytes
        original_checkpoint_read = od09_freeze.read_candidate_checkpoint_with_snapshots
        consumer_checkpoints = []
        first_checkpoint_read = True
        checkpoint_read_in_progress = False
        consumer_open_written = False
        checkpoint_read_count = 0

        def atomic_write(path, raw):
            temporary = path.with_name(path.name + ".tmp")
            with temporary.open("xb") as stream:
                stream.write(raw)
                stream.flush()
                os.fsync(stream.fileno())
            os.rename(temporary, path)

        def wait_for(path, label):
            deadline = time.monotonic() + 120
            while not path.exists():
                if time.monotonic() >= deadline:
                    raise TimeoutError("等待父程序訊號逾時：" + label)
                time.sleep(0.01)

        class ReadGate:
            def __init__(self, stream):
                self.stream = stream

            def __enter__(self):
                self.stream.__enter__()
                return self

            def __exit__(self, *args):
                return self.stream.__exit__(*args)

            def read(self, *args, **kwargs):
                global checkpoint_read_count, consumer_open_written
                if checkpoint_read_in_progress and not consumer_open_written:
                    consumer_open_written = True
                    atomic_write(open_marker, b"consumer-open\\n")
                    wait_for(go_file, "consumer-go")
                raw = self.stream.read(*args, **kwargs)
                if checkpoint_read_in_progress:
                    checkpoint_read_count += 1
                    capture_file = capture_dir / f"read-{checkpoint_read_count:02d}.bin"
                    atomic_write(capture_file, raw)
                return raw

            def __getattr__(self, name):
                return getattr(self.stream, name)

        def gated_fdopen(fd, *args, **kwargs):
            return ReadGate(original_fdopen(fd, *args, **kwargs))

        def gated_verified_read(snapshot, *, label):
            global checkpoint_read_in_progress, first_checkpoint_read
            is_checkpoint = label == "候選開跑 checkpoint-file"
            wait_for_registration = is_checkpoint and first_checkpoint_read
            if not is_checkpoint:
                return original_verified_read(snapshot, label=label)
            checkpoint_read_in_progress = True
            if wait_for_registration:
                first_checkpoint_read = False
            try:
                return original_verified_read(snapshot, label=label)
            finally:
                checkpoint_read_in_progress = False
                if wait_for_registration:
                    wait_for(registration_done, "registration-done")

        def record_checkpoint_read(*args, **kwargs):
            value = original_checkpoint_read(*args, **kwargs)
            consumer_checkpoints.append(value[0])
            return value

        od09_freeze.os.fdopen = gated_fdopen
        od09_freeze._read_verified_bytes = gated_verified_read
        od09_freeze.read_candidate_checkpoint_with_snapshots = record_checkpoint_read
        earliest = od09_consume.earliest_candidate_start(
            {"entries": []}, ledger_path=ledger, checkpoint_file=checkpoint
        )
        print(json.dumps({"earliest": earliest, "checkpoints": consumer_checkpoints}, sort_keys=True))
    """)
    consumer_script_path = tmp_path / "consumer-read-wrapper.py"
    consumer_script_path.write_bytes(consumer_script.encode("utf-8"))
    child_env = os.environ.copy()
    existing_pythonpath = child_env.get("PYTHONPATH")
    child_env["PYTHONPATH"] = str(ROOT) + (
        os.pathsep + existing_pythonpath if existing_pythonpath else ""
    )
    consumer = subprocess.Popen(
        [
            sys.executable,
            str(consumer_script_path),
            str(ledger),
            str(checkpoint),
            str(consumer_open),
            str(consumer_go),
            str(consumer_capture_dir),
            str(registration_done),
        ],
        cwd=ROOT,
        env=child_env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    registration: subprocess.Popen[str] | None = None
    try:
        consumer_ready = _wait_for_marker_or_exit(consumer_open, consumer)
        assert consumer_ready == "marker", "consumer 未在 checkpoint handle 開啟期間寫出 marker"
        registration = _spawn_wrapped_registration(
            tmp_path,
            name="consumer-registration",
            conflict_marker=conflict_marker,
            event_log=event_log,
            acceptance=env.acceptance,
            ledger=ledger,
            checkpoint=checkpoint,
            run_id="r9-consumer-interleave",
        )
        if os.name == "nt":
            _wait_for_marker_or_exit(conflict_marker, registration)
        else:
            deadline = time.monotonic() + 120
            while registration.poll() is None:
                if time.monotonic() >= deadline:
                    raise AssertionError("POSIX registration 子程序未在 consumer 放行前結束")
                time.sleep(0.01)
        consumer_go.write_bytes(b"go\n")
        registration_stdout, registration_stderr = registration.communicate(timeout=120)
        registration_result = subprocess.CompletedProcess(
            registration.args,
            registration.returncode,
            registration_stdout,
            registration_stderr,
        )
        registration_done.write_bytes(b"done\n")
        consumer_stdout, consumer_stderr = consumer.communicate(timeout=120)
    finally:
        consumer_go.write_bytes(b"go\n")
        registration_done.write_bytes(b"done\n")
        for process in (consumer, registration):
            if process is not None and process.poll() is None:
                process.kill()
                process.communicate()

    assert registration is not None
    assert registration_result.returncode == 0, registration_result.stderr
    replace_events = _read_replace_events(event_log)
    _assert_replace_wrapper_platform_result(conflict_marker, replace_events)
    assert consumer_open.read_bytes() == b"consumer-open\n"
    old_rows = [json.loads(line) for line in history.splitlines() if line]
    old_anchor = {
        "sha256": hashlib.sha256(history).hexdigest(),
        "records": len(old_rows),
    }
    old_earliest = min(
        _od09().parse_candidate_started_at(
            row.get("started_at"), name=f"舊帳本第 {number} 行 started_at"
        )
        for number, row in enumerate(old_rows, start=1)
    ).isoformat()
    consumer_result = json.loads(consumer_stdout.strip().splitlines()[-1])
    assert consumer_result["earliest"] == old_earliest

    new_checkpoint = checkpoint.read_bytes()
    final_ledger = ledger.read_bytes()
    consumer_reads = [
        path.read_bytes() for path in sorted(consumer_capture_dir.glob("read-*.bin"))
    ]
    assert len(consumer_reads) <= _od09().CHECKPOINT_READ_MAX_ATTEMPTS
    assert consumer_reads == [old_checkpoint, new_checkpoint]
    assert all(raw in {old_checkpoint, new_checkpoint} for raw in consumer_reads)
    captured_doc = json.loads(consumer_reads[0])
    assert {
        "sha256": captured_doc["sha256"],
        "records": captured_doc["records"],
    } == old_anchor
    registration_json = _cli_json(registration_result)
    assert consumer_result["checkpoints"] == [registration_json["ledger_checkpoint"]]
    assert registration_json["ledger_checkpoint"] == {
        "sha256": hashlib.sha256(final_ledger).hexdigest(),
        "records": 3,
    }
    assert registration_json["ledger_checkpoint"] == {
        "sha256": json.loads(new_checkpoint)["sha256"],
        "records": json.loads(new_checkpoint)["records"],
    }
    assert final_ledger.startswith(history)
