from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

import pytest


pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

REPO_ROOT = Path(__file__).resolve().parents[1]
ROUTER = REPO_ROOT / "sw_core" / "assets" / "tools" / "minicom_router.sh"


def _row(
    state: str,
    *,
    com: str = "COM20",
    last_error: str | None = None,
    reprobe_attempts: int = 0,
    reprobe_exhausted: bool = False,
    last_error_detail: str | None = None,
) -> dict[str, object]:
    result: dict[str, object] = {
        "alias": "test-target",
        "com": com,
        "reprobe_attempts": reprobe_attempts,
        "reprobe_exhausted": reprobe_exhausted,
        "session_id": "session-test",
        "state": state,
    }
    if last_error is not None:
        result["last_error"] = last_error
    if last_error_detail is not None:
        result["last_error_detail"] = last_error_detail
    return result


def _snapshot(*rows: dict[str, object]) -> dict[str, object]:
    return {"ok": True, "sessions": list(rows)}


def _write_executable(path: Path, content: str) -> None:
    path.write_text(content, encoding="utf-8")
    path.chmod(0o755)


def _run_router(
    tmp_path: Path,
    snapshots: list[dict[str, object]],
    *,
    selector: str | None = "COM20",
    attach_exit: int = 1,
    attach_response: dict[str, object] | None = None,
    wait_ready: bool = False,
) -> tuple[subprocess.CompletedProcess[str], list[dict[str, object]], list[str]]:
    cli_path = tmp_path / "serialwrap"
    minicom_path = tmp_path / "minicom"
    state_path = tmp_path / "snapshots.json"
    calls_path = tmp_path / "cli-calls.jsonl"
    minicom_args_path = tmp_path / "minicom-args.json"
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    state_path.write_text(json.dumps(snapshots), encoding="utf-8")
    attach_payload = attach_response or {"ok": False, "error_code": "SESSION_NOT_READY"}

    _write_executable(
        cli_path,
        f"#!{sys.executable}\n"
        "import json, os, sys\n"
        "args = sys.argv[1:]\n"
        "if args[:1] == ['--socket']:\n"
        "    args = args[2:]\n"
        "calls_path = os.environ['FAKE_CLI_CALLS']\n"
        "calls = []\n"
        "if os.path.exists(calls_path):\n"
        "    with open(calls_path, encoding='utf-8') as source:\n"
        "        calls = [json.loads(line) for line in source if line.strip()]\n"
        "with open(calls_path, 'a', encoding='utf-8') as target:\n"
        "    target.write(json.dumps({'args': args}) + '\\n')\n"
        "if args[:2] == ['session', 'list']:\n"
        "    index = sum(call['args'][:2] == ['session', 'list'] for call in calls)\n"
        "    with open(os.environ['FAKE_SNAPSHOTS'], encoding='utf-8') as source:\n"
        "        snapshots = json.load(source)\n"
        "    result = snapshots[min(index, len(snapshots) - 1)]\n"
        "    print(json.dumps(result))\n"
        "    raise SystemExit(0 if result.get('ok') else 1)\n"
        "if args[:2] == ['session', 'attach']:\n"
        "    print(os.environ['FAKE_ATTACH_RESPONSE'])\n"
        "    raise SystemExit(int(os.environ['FAKE_ATTACH_EXIT']))\n"
        "if args[:2] == ['session', 'console-attach']:\n"
        "    print(json.dumps({'ok': True, 'client_id': 'client-test', 'vtty': os.environ['FAKE_VTTY']}))\n"
        "    raise SystemExit(0)\n"
        "if args[:2] == ['session', 'console-detach']:\n"
        "    print('{\"ok\":true}')\n"
        "    raise SystemExit(0)\n"
        "print('{\"ok\":true}')\n",
    )
    _write_executable(
        minicom_path,
        f"#!{sys.executable}\n"
        "import json, os, sys\n"
        "with open(os.environ['FAKE_MINICOM_ARGS'], 'w', encoding='utf-8') as target:\n"
        "    json.dump(sys.argv[1:], target)\n"
        "raise SystemExit(int(os.environ.get('FAKE_MINICOM_EXIT', '0')))\n",
    )
    _write_executable(fake_bin / "sleep", "#!/bin/sh\nexit 0\n")

    env = os.environ.copy()
    env.update(
        {
            "ATTACH_WHEN_NOT_READY": "1",
            "BLOG_DIR": str(tmp_path / "blog"),
            "FAKE_ATTACH_EXIT": str(attach_exit),
            "FAKE_ATTACH_RESPONSE": json.dumps(attach_payload),
            "FAKE_CLI_CALLS": str(calls_path),
            "FAKE_MINICOM_ARGS": str(minicom_args_path),
            "FAKE_SNAPSHOTS": str(state_path),
            "FAKE_VTTY": str(tmp_path / "fake-vtty"),
            "MINICOM_AUTO_CAPTURE": "0",
            "MINICOM_BIN": str(minicom_path),
            "MINICOM_CAPTURE_MODE": "off",
            "MINICOM_DEFAULT_COLOR": "",
            "MINICOM_WAIT_READY": "1" if wait_ready else "0",
            "MINICOM_WAIT_READY_TICKS": "1",
            "PATH": f"{fake_bin}:{env.get('PATH', '')}",
            "SERIALWRAP_ATTACH_WAIT_TICKS": "1",
            "SERIALWRAP_AUTO_START_DAEMON": "0",
            "SERIALWRAP_BIN": str(cli_path),
            "SERIALWRAP_PREFERRED_COM": "COM20",
            "SERIALWRAP_SOCKET": str(tmp_path / "fake-serialwrap.sock"),
        }
    )
    env.pop("MINICOM_RAW_DEVICE", None)
    argv = ["bash", str(ROUTER)]
    if selector is not None:
        argv.append(selector)
    result = subprocess.run(
        argv,
        check=False,
        cwd=REPO_ROOT,
        env=env,
        capture_output=True,
        text=True,
    )
    calls = [json.loads(line) for line in calls_path.read_text(encoding="utf-8").splitlines()]
    minicom_args = json.loads(minicom_args_path.read_text(encoding="utf-8")) if minicom_args_path.exists() else []
    return result, calls, minicom_args


def test_explicit_wait_failure_reports_latest_state(tmp_path: Path) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path,
        [
            _snapshot(_row("ATTACHING", last_error="OLD_ERROR")),
            _snapshot(_row("ATTACHING", last_error="OLD_ERROR")),
            _snapshot(
                _row(
                    "DETACHED",
                    last_error="LOGIN_PROMPT_TIMEOUT",
                    reprobe_attempts=4,
                    reprobe_exhausted=True,
                    last_error_detail="private RX detail",
                )
            ),
        ],
        attach_response={"ok": False, "error_code": "SESSION_NOT_READY", "error": "private attach detail"},
    )

    assert result.returncode != 0
    assert "COM20" in result.stderr
    assert "attach_exit=1" in result.stderr
    assert "attach_error=SESSION_NOT_READY" in result.stderr
    assert "state=DETACHED" in result.stderr
    assert "last_error=LOGIN_PROMPT_TIMEOUT" in result.stderr
    assert "reprobe_attempts=4" in result.stderr
    assert "reprobe_exhausted=true" in result.stderr
    assert "private RX detail" not in result.stderr
    assert "private attach detail" not in result.stderr
    assert any(call["args"][:2] == ["session", "attach"] for call in calls)
    assert not minicom_args


def test_default_selector_wait_failure_reports_latest_state(tmp_path: Path) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path,
        [
            _snapshot(_row("ATTACHING", last_error="OLD_ERROR")),
            _snapshot(_row("ATTACHING", last_error="OLD_ERROR")),
            _snapshot(_row("DETACHED", last_error="POST_LOGIN_CMD_TIMEOUT", reprobe_attempts=3)),
        ],
        selector=None,
        attach_response={"ok": False, "error_code": "SESSION_NOT_READY"},
    )

    assert result.returncode != 0
    assert "COM20" in result.stderr
    assert "state=DETACHED" in result.stderr
    assert "last_error=POST_LOGIN_CMD_TIMEOUT" in result.stderr
    attach_calls = [call["args"] for call in calls if call["args"][:2] == ["session", "attach"]]
    assert attach_calls == [["session", "attach", "--selector", "COM20"]]
    assert not minicom_args


def test_attach_nonzero_with_attached_still_opens_broker_console(tmp_path: Path) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path,
        [_snapshot(_row("ATTACHING")), _snapshot(_row("ATTACHED", last_error="LOGIN_PROMPT_TIMEOUT"))],
        attach_response={"ok": False, "error_code": "SESSION_NOT_READY"},
    )

    assert result.returncode == 0
    assert any(call["args"][:2] == ["session", "console-attach"] for call in calls)
    assert minicom_args


def test_attached_console_runs_without_waiting_for_ready(tmp_path: Path) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path,
        [_snapshot(_row("ATTACHED", last_error="LOGIN_PROMPT_TIMEOUT"))],
    )

    assert result.returncode == 0
    assert not any(call["args"][:2] == ["session", "attach"] for call in calls)
    assert any(call["args"][:2] == ["session", "console-attach"] for call in calls)
    assert minicom_args


def test_transport_failure_reports_nonzero_without_direct_open(tmp_path: Path) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path,
        [
            _snapshot(_row("ATTACHING")),
            _snapshot(_row("ATTACHING")),
            _snapshot(_row("DETACHED", last_error="BRIDGE_DOWN:device removed")),
        ],
        attach_response={"ok": False, "error_code": "BRIDGE_DOWN"},
    )

    assert result.returncode != 0
    assert not any(call["args"][:2] == ["session", "console-attach"] for call in calls)
    assert not minicom_args


def test_wait_ready_opt_in_continues_after_attach_wait_failure(tmp_path: Path) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path,
        [
            _snapshot(_row("ATTACHING")),
            _snapshot(_row("ATTACHING")),
            _snapshot(_row("ATTACHING", last_error="LOGIN_PROMPT_TIMEOUT", reprobe_attempts=1)),
            _snapshot(_row("READY")),
        ],
        wait_ready=True,
    )

    assert result.returncode == 0
    assert "MINICOM_WAIT_READY=1" in result.stderr
    assert "state=ATTACHING" in result.stderr
    assert "last_error=LOGIN_PROMPT_TIMEOUT" in result.stderr
    assert any(call["args"][:2] == ["session", "console-attach"] for call in calls)
    assert minicom_args


def test_wait_ready_opt_in_polls_selected_session_without_reprobe_hint(tmp_path: Path) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path,
        [
            _snapshot(_row("ATTACHING")),
            _snapshot(_row("ATTACHING")),
            _snapshot(_row("ATTACHING")),
            _snapshot(_row("READY")),
        ],
        wait_ready=True,
    )

    assert result.returncode == 0
    assert "state=ATTACHING" in result.stderr
    assert "MINICOM_WAIT_READY=1" in result.stderr
    assert any(call["args"][:2] == ["session", "console-attach"] for call in calls)
    assert minicom_args


def test_rpc_unavailable_reports_failure_without_silent_exit(tmp_path: Path) -> None:
    result, calls, minicom_args = _run_router(tmp_path, [{"ok": False, "error_code": "DAEMON_UNAVAILABLE", "sessions": []}])

    assert result.returncode != 0
    assert "broker not ready" in result.stderr
    assert not any(call["args"][:2] == ["session", "console-attach"] for call in calls)
    assert not minicom_args


def test_wait_ready_polls_selected_session_after_snapshot_temporarily_loses_row(tmp_path: Path) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path,
        [
            _snapshot(_row("ATTACHING")),
            _snapshot(_row("ATTACHING")),
            _snapshot(),
            _snapshot(_row("READY")),
        ],
        wait_ready=True,
    )

    assert result.returncode == 0
    assert "MINICOM_WAIT_READY=1" in result.stderr
    assert any(call["args"][:2] == ["session", "console-attach"] for call in calls)
    assert minicom_args


def test_wait_ready_polls_selected_session_after_temporary_query_failure(tmp_path: Path) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path,
        [
            _snapshot(_row("ATTACHING")),
            _snapshot(_row("ATTACHING")),
            {"ok": False, "error_code": "DAEMON_UNAVAILABLE", "sessions": []},
            _snapshot(_row("READY")),
        ],
        wait_ready=True,
    )

    assert result.returncode == 0
    assert "MINICOM_WAIT_READY=1" in result.stderr
    assert any(call["args"][:2] == ["session", "console-attach"] for call in calls)
    assert minicom_args


def test_wait_ready_selected_session_times_out_with_diagnostic(tmp_path: Path) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path,
        [
            _snapshot(_row("ATTACHING")),
            _snapshot(_row("ATTACHING")),
            _snapshot(_row("ATTACHING")),
            _snapshot(_row("ATTACHING")),
        ],
        wait_ready=True,
    )

    assert result.returncode != 0
    assert "等待 READY 逾時" in result.stderr
    assert not any(call["args"][:2] == ["session", "console-attach"] for call in calls)
    assert not minicom_args


def _stale_row(state: str, *, com: str = "COM20") -> dict[str, object]:
    return {**_row(state, com=com), "stale": True, "stale_reason": "actor_unresponsive"}


@pytest.mark.parametrize("state", ["READY", "ATTACHED"])
def test_bc50_auto_console_skips_stale_row(tmp_path: Path, state: str) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path, [_snapshot(_stale_row(state), _row(state, com="COM21"))], selector=None,
    )
    assert result.returncode == 0, result.stderr
    attaches = [call["args"] for call in calls if call["args"][:2] == ["session", "console-attach"]]
    assert len(attaches) == 1
    assert attaches[0][attaches[0].index("--selector") + 1] == "COM21"
    assert minicom_args


@pytest.mark.parametrize("wait_ready", [False, True])
def test_bc50_explicit_stale_console_reports_unresponsive(tmp_path: Path, wait_ready: bool) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path, [_snapshot(_stale_row("READY"))], wait_ready=wait_ready,
    )
    assert result.returncode != 0
    assert "COM20" in result.stderr
    assert "未回應" in result.stderr
    assert not minicom_args
    assert not [call for call in calls if call["args"][:2] in [["session", "attach"], ["session", "console-attach"]]]


def test_bc50_attach_wait_does_not_accept_stale_ready(tmp_path: Path) -> None:
    result, calls, minicom_args = _run_router(
        tmp_path, [_snapshot(_row("DETACHED")), _snapshot(_stale_row("READY"))],
    )
    assert result.returncode != 0
    assert "COM20" in result.stderr
    assert "未回應" in result.stderr
    assert not minicom_args
    assert not [call for call in calls if call["args"][:2] == ["session", "console-attach"]]
