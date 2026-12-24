from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import threading
import textwrap

import pytest

from wait_limits import EVENT_WAIT_S
from sw_core import cli

# POSIX-only：sw_core/remote_tunnel.py:10 頂層 import fcntl，原生 Windows 無此模組；非 POSIX 整檔略過、不 import。
if os.name != "posix":
    pytest.skip("bench connect 依賴 POSIX fcntl（remote_tunnel.py:10）", allow_module_level=True)

from sw_core import remote_tunnel as rt  # noqa: E402

pytestmark = [pytest.mark.posix_only, pytest.mark.memory_only]


def _write_yaml(path: Path, content: str) -> None:
    path.write_text(textwrap.dedent(content).lstrip(), encoding="utf-8")


def _write_benches_file(path: Path) -> None:
    _write_yaml(
        path,
        """
        benches:
          eit-test:
            target: eit@eit-test.hamanpaul.cc
            remote_socket: /tmp/serialwrap/serialwrapd.sock
            local_port: 7777
            ssh_opts:
              - "-o"
              - "ProxyCommand=cloudflared access ssh --hostname %h"
              - "-i"
              - "~/.ssh/id_ed25519_serialwrap_bench"
            autossh: true
        """,
    )


def _bench_state_path() -> Path:
    return Path(os.environ["SERIALWRAP_STATE_DIR"]) / "benches.state.json"


def _read_endpoint_memory(path: Path) -> dict[str, str]:
    if not path.exists():
        return {}
    payload = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(payload, dict):
        pytest.fail("benches.state.json 必須維持 object")
    benches = payload.get("benches")
    if benches is None:
        return payload
    if not isinstance(benches, dict):
        pytest.fail("benches.state.json 的 benches 欄位必須是 object")
    return benches


def _connect_subparser(parser: argparse.ArgumentParser) -> argparse.ArgumentParser | None:
    for action in parser._actions:
        if isinstance(action, argparse._SubParsersAction):
            subparser = action.choices.get("connect")
            if isinstance(subparser, argparse.ArgumentParser):
                return subparser
    return None


def _benches_subparser(parser: argparse.ArgumentParser) -> argparse.ArgumentParser | None:
    for action in parser._actions:
        if isinstance(action, argparse._SubParsersAction):
            subparser = action.choices.get("benches")
            if isinstance(subparser, argparse.ArgumentParser):
                return subparser
    return None


def _run_main(argv: list[str], capsys: pytest.CaptureFixture[str]) -> tuple[int, dict | None]:
    try:
        rc = cli.main(argv)
    except SystemExit as exc:
        pytest.fail(f"cli.main({argv!r}) 不應以 SystemExit 結束：{exc.code}")
    out = capsys.readouterr().out
    return rc, json.loads(out) if out.strip() else None


def _run_connect(argv: list[str], capsys: pytest.CaptureFixture[str]) -> tuple[int, dict | None]:
    parser = cli.build_parser()
    if _connect_subparser(parser) is None:
        pytest.fail("serialwrap connect 尚未實作；Task 2.1 先以 RED 測試鎖定 connect CLI 契約")
    try:
        parser.parse_args(["connect", *argv])
    except SystemExit as exc:
        pytest.fail(f"serialwrap connect 參數契約尚未完成：{exc.code}")
    return _run_main(["connect", *argv], capsys)


def _run_benches(capsys: pytest.CaptureFixture[str]) -> tuple[int, dict | None]:
    parser = cli.build_parser()
    if _benches_subparser(parser) is None:
        pytest.fail("serialwrap benches 尚未實作；Task 2.5 先以 RED 測試鎖定 benches CLI 契約")
    try:
        parser.parse_args(["benches"])
    except SystemExit as exc:
        pytest.fail(f"serialwrap benches 參數契約尚未完成：{exc.code}")
    return _run_main(["benches"], capsys)


def _parse_bench_args(argv: list[str]) -> argparse.Namespace:
    parser = cli.build_parser()
    try:
        return parser.parse_args(argv)
    except SystemExit as exc:
        pytest.fail(f"serialwrap --bench 參數契約尚未完成：{exc.code}")


def _stub_resolve_ssh_bin(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(rt, "resolve_ssh_bin", lambda via: f"/usr/bin/{via}")


def _expected_connect_identity() -> str:
    return rt.compute_identity(
        rt.TunnelSpec(
            role="connect",
            ssh_target="eit@eit-test.hamanpaul.cc",
            port=7777,
            remote_socket="/tmp/serialwrap/serialwrapd.sock",
            via="autossh",
            ssh_opts=(
                "-o",
                "ProxyCommand=cloudflared access ssh --hostname %h",
                "-i",
                "~/.ssh/id_ed25519_serialwrap_bench",
            ),
        )
    )


@pytest.mark.parametrize(
    "argv",
    [
        ["connect"],
        ["--bench", "eit-test", "connect"],
        ["connect", "eit-test", "--bogus"],
        ["--timeout", "connect", "eit-test"],
        ["--timeout=connect", "eit-test"],
        ["--endpoint", "connect", "eit-test"],
        ["--endpoint=connect", "eit-test"],
        ["--socket", "connect", "eit-test"],
        ["--socket=connect", "eit-test"],
        ["--retries=connect", "eit-test"],
    ],
)
def test_connect_parse_errors_return_structured_invalid_args(
    argv: list[str], capsys: pytest.CaptureFixture[str]
) -> None:
    rc, obj = _run_main(argv, capsys)

    assert rc == 1
    assert obj is not None
    assert obj["ok"] is False
    assert obj["error_code"] == "INVALID_ARGS"


def test_connect_known_code_opens_connect_tunnel_with_bench_settings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_benches_file(benches_path)
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))
    _stub_resolve_ssh_bin(monkeypatch)
    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {"spare-bench": "tcp://127.0.0.1:7788"},
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    captured: dict[str, object] = {}

    def fake_open(spec, run_dir, **kwargs):
        captured["spec"] = spec
        captured["run_dir"] = run_dir
        return {
            "ok": True,
            "status": "active",
            "role": spec.role,
            "listen_port": spec.local or spec.port,
        }

    monkeypatch.setattr(rt, "open_tunnel", fake_open)

    rc, obj = _run_connect(["eit-test"], capsys)

    assert rc == 0
    assert obj is not None
    assert obj["ok"] is True
    assert obj["status"] == "active"
    spec = captured["spec"]
    assert spec.role == "connect"
    assert spec.ssh_target == "eit@eit-test.hamanpaul.cc"
    assert spec.port == 7777
    assert (spec.local or spec.port) == 7777
    assert spec.remote_socket == "/tmp/serialwrap/serialwrapd.sock"
    assert spec.via == "autossh"
    assert spec.ssh_opts == (
        "-o",
        "ProxyCommand=cloudflared access ssh --hostname %h",
        "-i",
        "~/.ssh/id_ed25519_serialwrap_bench",
    )
    entries = _read_endpoint_memory(state_path)
    assert entries["eit-test"] == "tcp://127.0.0.1:7777"
    assert entries["spare-bench"] == "tcp://127.0.0.1:7788"


def test_connect_unknown_code_returns_structured_json_error(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_benches_file(benches_path)
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))

    rc, obj = _run_connect(["missing-code"], capsys)

    assert rc == 1
    assert obj is not None
    assert obj["ok"] is False
    assert "error_code" in obj


def test_remember_bench_endpoint_serializes_concurrent_updates_and_preserves_all_entries(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {"existing-bench": "tcp://127.0.0.1:7000"},
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    real_load = cli._load_bench_state_doc
    load_gate = threading.Barrier(2)
    start_gate = threading.Barrier(2)
    errors: list[BaseException] = []

    def gated_load(path: str):
        payload, benches = real_load(path)
        try:
            # 判準：正確實作以鎖序列化讀寫，兩方到不了同一個 barrier，此處本來就會逾時；
            # 放長只會拖慢綠燈路徑，故保留短上限
            load_gate.wait(timeout=0.5)
        except threading.BrokenBarrierError:
            pass
        return payload, benches

    monkeypatch.setattr(cli, "_load_bench_state_doc", gated_load)

    def worker(code: str, endpoint: str) -> None:
        try:
            start_gate.wait(timeout=EVENT_WAIT_S)
            cli._remember_bench_endpoint(code, endpoint)
        except BaseException as exc:  # pragma: no cover - asserted below
            errors.append(exc)

    threads = [
        threading.Thread(
            target=worker,
            args=("bench-a", "tcp://127.0.0.1:7001"),
            name="remember-bench-a",
        ),
        threading.Thread(
            target=worker,
            args=("bench-b", "tcp://127.0.0.1:7002"),
            name="remember-bench-b",
        ),
    ]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=5.0)

    assert not [thread.name for thread in threads if thread.is_alive()]
    assert errors == []
    assert _read_endpoint_memory(state_path) == {
        "bench-a": "tcp://127.0.0.1:7001",
        "bench-b": "tcp://127.0.0.1:7002",
        "existing-bench": "tcp://127.0.0.1:7000",
    }


def test_connect_close_closes_tunnel_and_clears_endpoint_memory(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_benches_file(benches_path)
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))

    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {
                "eit-test": "tcp://127.0.0.1:7777",
                "spare-bench": "tcp://127.0.0.1:7788",
            },
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    captured: dict[str, object] = {}

    def fake_close(run_dir, selector, **kwargs):
        captured["run_dir"] = run_dir
        captured["selector"] = selector
        return {"ok": True, "closed": [7777]}

    monkeypatch.setattr(rt, "close", fake_close)
    monkeypatch.setattr(rt, "status", lambda run_dir: {"ok": True, "tunnels": []})

    rc, obj = _run_connect(["eit-test", "--close"], capsys)

    assert rc == 0
    assert obj is not None
    assert obj["ok"] is True
    assert obj["closed"] == [7777]
    assert str(captured["selector"]) == "7777"
    entries = _read_endpoint_memory(state_path)
    assert "eit-test" not in entries
    assert entries["spare-bench"] == "tcp://127.0.0.1:7788"


def test_connect_close_uses_remembered_endpoint_port_when_config_local_port_drifted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_yaml(
        benches_path,
        """
        benches:
          eit-test:
            target: eit@eit-test.hamanpaul.cc
            remote_socket: /tmp/serialwrap/serialwrapd.sock
            local_port: 7788
            ssh_opts:
              - "-o"
              - "ProxyCommand=cloudflared access ssh --hostname %h"
              - "-i"
              - "~/.ssh/id_ed25519_serialwrap_bench"
            autossh: true
        """,
    )
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))

    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {
                "eit-test": "tcp://127.0.0.1:7777",
                "spare-bench": "tcp://127.0.0.1:7788",
            },
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    active_ports = {7777}
    close_calls: list[str] = []

    def fake_close(run_dir, selector, **kwargs):
        close_calls.append(str(selector))
        if str(selector) == "7777":
            active_ports.discard(7777)
            return {"ok": True, "closed": [7777]}
        return {"ok": True, "closed": [7788]}

    def fake_status(run_dir):
        tunnels: list[dict[str, object]] = []
        if 7777 in active_ports:
            tunnels.append(
                {
                    "listen_port": 7777,
                    "status": "active",
                    "role": "connect",
                    "identity": rt.compute_identity(
                        rt.TunnelSpec(
                            role="connect",
                            ssh_target="eit@eit-test.hamanpaul.cc",
                            port=7777,
                            remote_socket="/tmp/serialwrap/serialwrapd.sock",
                            via="autossh",
                            ssh_opts=(
                                "-o",
                                "ProxyCommand=cloudflared access ssh --hostname %h",
                                "-i",
                                "~/.ssh/id_ed25519_serialwrap_bench",
                            ),
                        )
                    ),
                    "endpoint": "tcp://127.0.0.1:7777",
                }
            )
        return {"ok": True, "tunnels": tunnels}

    monkeypatch.setattr(rt, "close", fake_close)
    monkeypatch.setattr(rt, "status", fake_status)

    rc, obj = _run_connect(["eit-test", "--close"], capsys)

    assert rc == 0
    assert obj is not None
    assert obj["ok"] is True
    assert obj["closed"] == [7777]
    assert close_calls == ["7777"]
    assert active_ports == set()
    entries = _read_endpoint_memory(state_path)
    assert "eit-test" not in entries
    assert entries["spare-bench"] == "tcp://127.0.0.1:7788"


@pytest.mark.parametrize(
    "existing_tunnel",
    [
        {
            "listen_port": 7777,
            "status": "active",
            "role": "expose",
            "identity": "expose-tunnel-identity",
            "endpoint": "tcp://127.0.0.1:7777",
        },
        {
            "listen_port": 7777,
            "status": "active",
            "role": "connect",
            "identity": "other-bench-connect-identity",
            "endpoint": "tcp://127.0.0.1:7777",
        },
    ],
)
def test_connect_close_rejects_conflicting_stateful_tunnel_without_closing_or_clearing_state(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    existing_tunnel: dict[str, object],
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_benches_file(benches_path)
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))

    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {
                "eit-test": "tcp://127.0.0.1:7777",
                "spare-bench": "tcp://127.0.0.1:7788",
            },
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    close_calls: list[str] = []

    def fake_close(run_dir, selector, **kwargs):
        close_calls.append(str(selector))
        return {"ok": True, "closed": [7777]}

    monkeypatch.setattr(rt, "close", fake_close)
    monkeypatch.setattr(rt, "status", lambda run_dir: {"ok": True, "tunnels": [existing_tunnel]})

    rc, obj = _run_connect(["eit-test", "--close"], capsys)

    assert rc == 1
    assert obj is not None
    assert obj["ok"] is False
    assert obj["error_code"] == "TUNNEL_CONFLICT"
    assert close_calls == []
    entries = _read_endpoint_memory(state_path)
    assert entries["eit-test"] == "tcp://127.0.0.1:7777"
    assert entries["spare-bench"] == "tcp://127.0.0.1:7788"


def test_connect_close_keeps_endpoint_memory_when_tunnel_still_exists(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_benches_file(benches_path)
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))

    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {
                "eit-test": "tcp://127.0.0.1:7777",
                "spare-bench": "tcp://127.0.0.1:7788",
            },
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    monkeypatch.setattr(rt, "close", lambda run_dir, selector, **kwargs: {"ok": True, "closed": [7777]})
    monkeypatch.setattr(
        rt,
        "status",
        lambda run_dir: {
            "ok": True,
            "tunnels": [
                {
                    "listen_port": 7777,
                    "status": "active",
                    "role": "connect",
                    "identity": _expected_connect_identity(),
                    "endpoint": "tcp://127.0.0.1:7777",
                }
            ],
        },
    )

    rc, obj = _run_connect(["eit-test", "--close"], capsys)

    assert rc == 1
    assert obj is not None
    assert obj["ok"] is False
    assert obj["error_code"] == "TUNNEL_STILL_ACTIVE"
    entries = _read_endpoint_memory(state_path)
    assert entries["eit-test"] == "tcp://127.0.0.1:7777"
    assert entries["spare-bench"] == "tcp://127.0.0.1:7788"


def test_connect_close_keeps_endpoint_memory_when_orphan_tunnel_still_exists(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_benches_file(benches_path)
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))

    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {
                "eit-test": "tcp://127.0.0.1:7777",
                "spare-bench": "tcp://127.0.0.1:7788",
            },
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    monkeypatch.setattr(rt, "close", lambda run_dir, selector, **kwargs: {"ok": True, "closed": [7777]})
    monkeypatch.setattr(
        rt,
        "status",
        lambda run_dir: {
            "ok": True,
            "tunnels": [
                {
                    "status": "orphan",
                    "control_path": "/tmp/serialwrap/remote/cm-7777",
                    "alive": True,
                }
            ],
        },
    )

    rc, obj = _run_connect(["eit-test", "--close"], capsys)

    assert rc == 1
    assert obj is not None
    assert obj["ok"] is False
    assert obj["error_code"] == "TUNNEL_STILL_ACTIVE"
    entries = _read_endpoint_memory(state_path)
    assert entries["eit-test"] == "tcp://127.0.0.1:7777"
    assert entries["spare-bench"] == "tcp://127.0.0.1:7788"


def test_connect_rolls_back_tunnel_when_state_write_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_benches_file(benches_path)
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))
    _stub_resolve_ssh_bin(monkeypatch)
    state_path = _bench_state_path()
    state_path.unlink(missing_ok=True)

    monkeypatch.setattr(
        rt,
        "open_tunnel",
        lambda spec, run_dir, **kwargs: {
            "ok": True,
            "status": "active",
            "role": spec.role,
            "listen_port": spec.local or spec.port,
        },
    )
    rollback_calls: list[str] = []

    def fake_close(run_dir, selector, **kwargs):
        rollback_calls.append(str(selector))
        return {"ok": True, "closed": [7777]}

    monkeypatch.setattr(rt, "close", fake_close)
    monkeypatch.setattr(rt, "status", lambda run_dir: {"ok": True, "tunnels": []})

    def boom(path: str, payload: dict[str, object]) -> None:
        raise OSError("disk full")

    monkeypatch.setattr(cli, "_write_bench_state_doc", boom)

    rc, obj = _run_connect(["eit-test"], capsys)

    assert rc == 1
    assert obj is not None
    assert obj["ok"] is False
    assert obj["error_code"] == "BENCH_STATE_IO_ERROR"
    assert rollback_calls == ["7777"]
    assert _read_endpoint_memory(state_path) == {}


def test_connect_does_not_rollback_existing_tunnel_when_state_write_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_benches_file(benches_path)
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))
    _stub_resolve_ssh_bin(monkeypatch)
    state_path = _bench_state_path()
    state_path.unlink(missing_ok=True)

    monkeypatch.setattr(
        rt,
        "open_tunnel",
        lambda spec, run_dir, **kwargs: {
            "ok": True,
            "already_running": True,
            "status": "active",
            "role": spec.role,
            "listen_port": spec.local or spec.port,
        },
    )
    rollback_calls: list[str] = []

    def fake_close(run_dir, selector, **kwargs):
        rollback_calls.append(str(selector))
        return {"ok": True, "closed": [7777]}

    monkeypatch.setattr(rt, "close", fake_close)

    def boom(path: str, payload: dict[str, object]) -> None:
        raise OSError("disk full")

    monkeypatch.setattr(cli, "_write_bench_state_doc", boom)

    rc, obj = _run_connect(["eit-test"], capsys)

    assert rc == 1
    assert obj is not None
    assert obj["ok"] is False
    assert obj["error_code"] == "BENCH_STATE_IO_ERROR"
    assert rollback_calls == []
    assert _read_endpoint_memory(state_path) == {}


def test_bench_routes_session_list_to_remembered_endpoint_before_config_fallback(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {"eit-test": "tcp://127.0.0.1:7777"},
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    class _RC:
        def socket_path(self) -> str:
            return "/cfg/live.sock"

        def mode(self) -> str:
            return "on-demand"

    monkeypatch.setattr(cli, "_safe_runtime_config", lambda: _RC())
    monkeypatch.setattr(cli, "_endpoint_alive", lambda endpoint: True)

    captured: dict[str, object] = {}

    def fake_rpc_call(endpoint, method, params, **kwargs):
        captured["endpoint"] = endpoint
        captured["method"] = method
        captured["params"] = params
        return {"ok": True, "sessions": []}

    monkeypatch.setattr(cli, "rpc_call", fake_rpc_call)

    args = _parse_bench_args(["--bench", "eit-test", "session", "list"])

    assert args.bench == "eit-test"

    rc, obj = _run_main(["--bench", "eit-test", "session", "list"], capsys)

    assert rc == 0
    assert obj == {"ok": True, "sessions": []}
    assert captured == {
        "endpoint": "tcp://127.0.0.1:7777",
        "method": "session.list",
        "params": {},
    }


def test_bench_requires_connect_hint_and_skips_local_fallback_when_endpoint_not_remembered(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {"other-bench": "tcp://127.0.0.1:7788"},
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    class _RC:
        def socket_path(self) -> str:
            return "/cfg/live.sock"

        def mode(self) -> str:
            return "on-demand"

    monkeypatch.setattr(cli, "_safe_runtime_config", lambda: _RC())
    monkeypatch.setattr(cli, "_endpoint_alive", lambda endpoint: True)

    rpc_calls: list[tuple[str, str, dict[str, object]]] = []

    def fake_rpc_call(endpoint, method, params, **kwargs):
        rpc_calls.append((endpoint, method, params))
        return {"ok": True, "sessions": []}

    monkeypatch.setattr(cli, "rpc_call", fake_rpc_call)

    args = _parse_bench_args(["--bench", "eit-02", "session", "list"])

    assert args.bench == "eit-02"

    rc, obj = _run_main(["--bench", "eit-02", "session", "list"], capsys)

    assert rc != 0
    assert obj is not None
    assert obj["ok"] is False
    assert "connect" in str(obj.get("message", ""))
    assert rpc_calls == []


@pytest.mark.parametrize(
    "argv",
    [
        ["--bench", "eit-missing", "daemon", "stop"],
        ["--bench", "eit-missing", "event", "list"],
        ["--bench", "eit-missing", "remote", "tester@relay:7777"],
    ],
)
def test_bench_missing_endpoint_returns_structured_error_for_direct_cli_paths(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], argv: list[str]
) -> None:
    state_path = _bench_state_path()
    state_path.unlink(missing_ok=True)

    rpc_calls: list[tuple[str, str, dict[str, object]]] = []

    def fake_rpc_call(endpoint, method, params, **kwargs):
        rpc_calls.append((endpoint, method, params))
        return {"ok": True}

    monkeypatch.setattr(cli, "rpc_call", fake_rpc_call)
    monkeypatch.setattr(rt, "resolve_ssh_bin", lambda via: f"/usr/bin/{via}")
    monkeypatch.setattr(rt, "open_tunnel", lambda *args, **kwargs: pytest.fail("remote 不應繼續開隧道"))

    rc, obj = _run_main(argv, capsys)

    assert rc == 1
    assert obj is not None
    assert obj["ok"] is False
    assert obj["error_code"] == "BENCH_ENDPOINT_NOT_REMEMBERED"
    assert "serialwrap connect eit-missing" in str(obj.get("message", ""))
    assert rpc_calls == []


def test_benches_lists_each_code_with_endpoint_memory_and_alive_state(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_yaml(
        benches_path,
        """
        benches:
          eit-offline:
            target: eit@eit-offline.hamanpaul.cc
            remote_socket: /tmp/serialwrap/serialwrapd.sock
            local_port: 7788
            ssh_opts: []
            autossh: false
          eit-test:
            target: eit@eit-test.hamanpaul.cc
            remote_socket: /tmp/serialwrap/serialwrapd.sock
            local_port: 7777
            ssh_opts:
              - "-o"
              - "ProxyCommand=cloudflared access ssh --hostname %h"
            autossh: true
        """,
    )
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))

    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {"eit-test": "tcp://127.0.0.1:7777"},
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    monkeypatch.setattr(
        rt,
        "status",
        lambda run_dir: {
            "ok": True,
            "tunnels": [
                {
                    "listen_port": 7777,
                    "role": "connect",
                    "alive": True,
                }
            ],
        },
    )

    rc, obj = _run_benches(capsys)

    assert rc == 0
    assert obj is not None
    assert obj["ok"] is True
    benches = {item["code"]: item for item in obj["benches"]}
    assert benches["eit-offline"]["endpoint"] is None
    assert benches["eit-offline"]["alive"] is False
    assert benches["eit-test"]["endpoint"] == "tcp://127.0.0.1:7777"
    assert benches["eit-test"]["alive"] is True


def test_benches_corrupted_remembered_endpoint_returns_invalid_bench_state(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_yaml(
        benches_path,
        """
        benches:
          eit-test:
            target: eit@eit-test.hamanpaul.cc
            remote_socket: /tmp/serialwrap/serialwrapd.sock
            local_port: 7777
            ssh_opts: []
            autossh: false
        """,
    )
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))

    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {"eit-test": ""},
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    monkeypatch.setattr(rt, "status", lambda run_dir: {"ok": True, "tunnels": []})

    rc, obj = _run_benches(capsys)

    assert rc == 1
    assert obj is not None
    assert obj["ok"] is False
    assert obj["error_code"] == "INVALID_BENCH_STATE"
    assert "serialwrap connect eit-test" in str(obj["message"])


@pytest.mark.parametrize(
    "endpoint",
    [
        "tcp://127.0.0.1:notaport",
        "tcp://192.0.2.10:7777",
        "unix:///tmp/serialwrap/serialwrapd.sock",
    ],
)
def test_nonempty_corrupted_remembered_endpoint_returns_invalid_bench_state(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    endpoint: str,
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_yaml(
        benches_path,
        """
        benches:
          eit-test:
            target: eit@eit-test.hamanpaul.cc
            remote_socket: /tmp/serialwrap/serialwrapd.sock
            local_port: 7777
            ssh_opts: []
            autossh: false
        """,
    )
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))

    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {"eit-test": endpoint},
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    monkeypatch.setattr(rt, "status", lambda run_dir: {"ok": True, "tunnels": []})
    monkeypatch.setattr(cli, "rpc_call", lambda *args, **kwargs: pytest.fail("不應繼續呼叫 rpc"))

    rc, obj = _run_benches(capsys)

    assert rc == 1
    assert obj is not None
    assert obj["ok"] is False
    assert obj["error_code"] == "INVALID_BENCH_STATE"
    assert "serialwrap connect eit-test" in str(obj["message"])

    rc, obj = _run_main(["--bench", "eit-test", "session", "list"], capsys)

    assert rc == 1
    assert obj is not None
    assert obj["ok"] is False
    assert obj["error_code"] == "INVALID_BENCH_STATE"
    assert "serialwrap connect eit-test" in str(obj["message"])


def test_benches_alive_follows_remembered_endpoint_when_config_local_port_drifted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_yaml(
        benches_path,
        """
        benches:
          eit-test:
            target: eit@eit-test.hamanpaul.cc
            remote_socket: /tmp/serialwrap/serialwrapd.sock
            local_port: 7788
            ssh_opts: []
            autossh: false
        """,
    )
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))

    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {"eit-test": "tcp://127.0.0.1:7777"},
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    monkeypatch.setattr(
        rt,
        "status",
        lambda run_dir: {
            "ok": True,
            "tunnels": [
                {
                    "listen_port": 7777,
                    "role": "connect",
                    "alive": True,
                }
            ],
        },
    )

    rc, obj = _run_benches(capsys)

    assert rc == 0
    assert obj is not None
    assert obj["ok"] is True
    benches = {item["code"]: item for item in obj["benches"]}
    assert benches["eit-test"]["endpoint"] == "tcp://127.0.0.1:7777"
    assert benches["eit-test"]["alive"] is True


def test_benches_alive_ignores_non_connect_tunnel_on_remembered_endpoint_port(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    benches_path = tmp_path / "benches.yaml"
    _write_yaml(
        benches_path,
        """
        benches:
          eit-test:
            target: eit@eit-test.hamanpaul.cc
            remote_socket: /tmp/serialwrap/serialwrapd.sock
            local_port: 7788
            ssh_opts: []
            autossh: false
        """,
    )
    monkeypatch.setenv("SERIALWRAP_BENCHES_FILE", str(benches_path))

    state_path = _bench_state_path()
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(
        json.dumps(
            {"eit-test": "tcp://127.0.0.1:7777"},
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ),
        encoding="utf-8",
    )

    monkeypatch.setattr(
        rt,
        "status",
        lambda run_dir: {
            "ok": True,
            "tunnels": [
                {
                    "listen_port": 7777,
                    "role": "expose",
                    "alive": True,
                }
            ],
        },
    )

    rc, obj = _run_benches(capsys)

    assert rc == 0
    assert obj is not None
    assert obj["ok"] is True
    benches = {item["code"]: item for item in obj["benches"]}
    assert benches["eit-test"]["endpoint"] == "tcp://127.0.0.1:7777"
    assert benches["eit-test"]["alive"] is False
