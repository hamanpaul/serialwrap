"""Stage 3 A/B 實例隔離、artifact 選定與 DUT 狀態檢查。"""

from __future__ import annotations

import json
import os
import re
import shutil
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path
from types import MappingProxyType
from typing import Any, Callable, Mapping

from . import ab_manifest, jsonio, proc
from .ab_manifest import AbManifest, AbSide
from .proc import Runner, run_cmd
from .reason_codes import HarnessError

ISOLATED_DIR_KEYS: tuple[str, ...] = (
    "SERIALWRAP_STATE_DIR",
    "SERIALWRAP_RUN_DIR",
    "SERIALWRAP_WAL_DIR",
    "SERIALWRAP_CONFIG_DIR",
    "SERIALWRAP_LOG_DIR",
    "SERIALWRAP_EVENTS_DIR",
    "SERIALWRAP_EVENTS_RUNTIME_DIR",
    "SERIALWRAP_BY_ID_DIR",
    "SERIALWRAP_BY_PATH_DIR",
)
EXPLICIT_KEYS: tuple[str, ...] = (
    "SERIALWRAP_PROFILE_DIR",
    "SERIALWRAP_DATA_DIR",
    "SERIALWRAP_TTYMCU_PATH",
    "SERIALWRAP_EVENTS_LOG_PATH",
)
ARTIFACT_KEYS: tuple[str, ...] = (
    "SERIALWRAP_CLI_EXE",
    "SERIALWRAP_DAEMON_EXE",
    "SERIALWRAP_AB_LABEL",
)
POPPED_KEYS: tuple[str, ...] = (
    "SERIALWRAP_ENDPOINT",
    "SERIALWRAP_TEST_DEVICE_ALLOWLIST",
)

READY_TIMEOUT_S = 120
READY_POLL_S = 1

_RUN_DIR_PREFIX = "sw-ab-"
_RUN_DIR_RECORD = "run-dir.txt"
_SHORT_TMP = Path("/tmp")
_RESET_TIMEOUT_S = 120.0
_QUERY_TIMEOUT_S = 60.0
_L15_DIRS: tuple[str, ...] = (
    "state",
    "run",
    "wal",
    "config",
    "log",
    "events",
    "events-run",
    "by-id",
    "by-path",
    "profiles",
    "data",
    "install",
)
_AB_LABEL_RE = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*")


@dataclass(frozen=True)
class Instance:
    """單側的一次性實例；env 唯讀，且不進入 repr。"""

    side: str
    round: int
    root: Path
    env: Mapping[str, str] = field(repr=False)
    report_dir: Path


def side_env(base_env: Mapping[str, str], *, side: str, round: int) -> dict[str, str]:
    """複製基礎環境並加入本次 A/B 側別標記。"""
    result = dict(base_env)
    result["SW_STAGE3_SIDE"] = side
    result["SW_STAGE3_ROUND"] = str(round)
    return result


def artifact_env(m: AbManifest, side: AbSide) -> dict[str, str]:
    """選定該側 CLI／daemon，並產生與 CLI 種類一致的 A/B label。"""
    if not isinstance(side.label, str) or not side.label:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "side label is invalid")
    implementation = ab_manifest._impl(side.manifest_doc, "cli")
    if not isinstance(implementation, str) or implementation not in {"rust", "python"}:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "CLI implementation is missing or unsupported")
    if not isinstance(m.run_id, str):
        raise HarnessError("HARNESS_MANIFEST_INVALID", "run id cannot form an A/B label")
    run_slug = m.run_id.replace(".", "-").replace("_", "-")
    label = f"{implementation}-{run_slug}-{side.label.lower()}"
    if _AB_LABEL_RE.fullmatch(label) is None:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "run id cannot form an A/B label")
    return {
        "SERIALWRAP_CLI_EXE": str(side.cli_exe),
        "SERIALWRAP_DAEMON_EXE": str(side.daemon_exe),
        "SERIALWRAP_AB_LABEL": label,
    }


def fresh_instance(
    m: AbManifest,
    side: AbSide,
    *,
    round: int,
    base_dir: Path,
    base_env: Mapping[str, str] | None = None,
) -> Instance:
    """建立不能重用的實例目錄，並準備該側執行環境。"""
    if isinstance(round, bool) or not isinstance(round, int) or round <= 0:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "round must be a positive integer")
    _side_position(m, side)
    if m.layer not in {"l1.5", "l2", "l3"}:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "unsupported A/B layer")
    if m.layer in {"l2", "l3"} and not _valid_endpoint(m.endpoint):
        raise HarnessError("HARNESS_MANIFEST_INVALID", "endpoint is required for hardware verification")

    allowlist_value = _windows_allowlist(m) if m.layer == "l1.5" and m.platform == "windows" else None
    try:
        base = Path(base_dir).resolve()
        base.mkdir(parents=True, exist_ok=True)
    except (OSError, RuntimeError, TypeError, ValueError) as exc:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "instance base directory is invalid") from exc

    root = base / f"r{round}-{side.label}"
    if os.path.lexists(str(root)):
        raise HarnessError("HARNESS_DUT_NOT_CLEAN", "instance root reused")

    source_env = os.environ if base_env is None else base_env
    try:
        inherited = dict(source_env)
    except (TypeError, ValueError) as exc:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "base environment is invalid") from exc
    if any(not isinstance(key, str) or not isinstance(value, str) for key, value in inherited.items()):
        raise HarnessError("HARNESS_MANIFEST_INVALID", "base environment keys and values must be strings")

    if m.layer == "l1.5":
        env_base = {key: value for key, value in inherited.items() if not key.startswith("SERIALWRAP_")}
    else:
        env_base = {key: value for key, value in inherited.items() if key not in POPPED_KEYS}
    env = side_env(env_base, side=side.label, round=round)
    env.update(artifact_env(m, side))

    run_dir: Path | None = None
    try:
        if os.name == "posix":
            os.mkdir(str(root), 0o700)
            os.chmod(str(root), 0o700)
        else:
            os.mkdir(str(root))
    except FileExistsError as exc:
        raise HarnessError("HARNESS_DUT_NOT_CLEAN", "instance root reused") from exc
    except OSError as exc:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "instance root could not be created") from exc

    try:
        report_dir = root / "report"
        report_dir.mkdir()
        if m.layer == "l1.5":
            for name in _L15_DIRS:
                (root / name).mkdir()
            env.update(_isolated_paths(root))
            if os.name == "nt":
                run_dir = root / "run"
            else:
                created = tempfile.mkdtemp(prefix="sw-ab-", dir="/tmp")
                run_dir = Path(created)
                os.chmod(str(run_dir), 0o700)
                (root / _RUN_DIR_RECORD).write_text(str(run_dir), encoding="utf-8")
            env["SERIALWRAP_RUN_DIR"] = str(run_dir)
            env["SERIALWRAP_PROFILE_DIR"] = str(root / "profiles")
            env["SERIALWRAP_DATA_DIR"] = str(root / "data")
            env["SERIALWRAP_TTYMCU_PATH"] = str(root / "run" / "dev" / "ttyMCU")
            env["SERIALWRAP_EVENTS_LOG_PATH"] = str(root / "events" / "events.ndjson")
            env["SERIALWRAP_INSTALL_ROOT"] = str(root / "install")
            env["SERIALWRAP_TEST_SYSTEM_CONFIG_PATH"] = str(root / "config" / "system-config.yaml")
            daemon_env_file = root / "config" / "daemon.env"
            daemon_env_file.write_bytes(b"")
            env["SERIALWRAP_DAEMON_ENV_FILE"] = str(daemon_env_file)
            if allowlist_value is not None:
                env["SERIALWRAP_TEST_DEVICE_ALLOWLIST"] = allowlist_value
            _copy_profiles(m, root / "profiles")
    except HarnessError:
        if run_dir is not None and os.name != "nt":
            _remove_created_run_dir(run_dir)
        raise
    except OSError as exc:
        if run_dir is not None and os.name != "nt":
            _remove_created_run_dir(run_dir)
        raise HarnessError("HARNESS_DUT_NOT_CLEAN", "instance setup failed") from exc
    except BaseException:
        if run_dir is not None and os.name != "nt":
            _remove_created_run_dir(run_dir)
        raise

    return Instance(
        side=side.label,
        round=round,
        root=root,
        env=MappingProxyType(dict(env)),
        report_dir=report_dir,
    )


def verify_clean(
    m: AbManifest,
    inst: Instance,
    side: AbSide,
    *,
    run: Runner = run_cmd,
    clock: Callable[[], float] = time.monotonic,
    sleep: Callable[[float], None] = time.sleep,
    state_dir: Path | None = None,
) -> list[str]:
    """回傳實例新鮮度或硬體狀態違規；空清單表示目前檢查通過。"""
    _side_position(m, side)
    if inst.side != side.label:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "instance side does not match manifest side")
    if m.layer == "l1.5":
        return _verify_l15(inst)
    if m.layer not in {"l2", "l3"}:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "unsupported A/B layer")
    return _verify_hardware(m, inst, side, run=run, clock=clock, sleep=sleep, state_dir=state_dir)


def cleanup_instance(inst: Instance) -> list[str]:
    """只刪除記錄檔與 env 完全相符的 POSIX 暫存 RUN_DIR。"""
    if os.name == "nt":
        return []
    return _cleanup_run_dir(inst.root, inst.env)


def _side_position(m: AbManifest, side: AbSide) -> int:
    for index, candidate in enumerate(m.sides):
        if side is candidate or side == candidate:
            expected = "A" if index == 0 else "B" if index == 1 else None
            if expected is None or side.label != expected:
                break
            return index
    raise HarnessError("HARNESS_MANIFEST_INVALID", "side is not at its manifest position")


def _valid_endpoint(endpoint: Any) -> bool:
    return isinstance(endpoint, str) and bool(endpoint.strip())


def _windows_allowlist(m: AbManifest) -> str | None:
    raw = m.test_device_allowlist
    if not isinstance(raw, (tuple, list)):
        raise HarnessError("HARNESS_MANIFEST_INVALID", "Windows device allowlist must be a list")
    normalized: list[str] = []
    seen: set[str] = set()
    for item in raw:
        if not isinstance(item, str) or not item.strip():
            raise HarnessError("HARNESS_MANIFEST_INVALID", "Windows device allowlist contains an empty entry")
        value = item.strip()
        folded = value.casefold()
        if folded in seen:
            raise HarnessError("HARNESS_MANIFEST_INVALID", "Windows device allowlist contains duplicates")
        seen.add(folded)
        normalized.append(value)

    if m.dut.transport != "com0com-pair" or m.dut.com_pair is None:
        return None
    if not isinstance(m.dut.com_pair, Mapping):
        raise HarnessError("HARNESS_MANIFEST_INVALID", "com0com pair is invalid")
    daemon_side = m.dut.com_pair.get("daemon_side")
    if not isinstance(daemon_side, str) or not daemon_side.strip():
        raise HarnessError("HARNESS_MANIFEST_INVALID", "com0com daemon endpoint is invalid")
    daemon_side = daemon_side.strip()
    if daemon_side.casefold() not in seen:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "daemon side is missing from test device allowlist")
    return daemon_side


def _isolated_paths(root: Path) -> dict[str, str]:
    return {
        "SERIALWRAP_STATE_DIR": str(root / "state"),
        "SERIALWRAP_WAL_DIR": str(root / "wal"),
        "SERIALWRAP_CONFIG_DIR": str(root / "config"),
        "SERIALWRAP_LOG_DIR": str(root / "log"),
        "SERIALWRAP_EVENTS_DIR": str(root / "events"),
        "SERIALWRAP_EVENTS_RUNTIME_DIR": str(root / "events-run"),
        "SERIALWRAP_BY_ID_DIR": str(root / "by-id"),
        "SERIALWRAP_BY_PATH_DIR": str(root / "by-path"),
    }


def _copy_profiles(m: AbManifest, destination: Path) -> None:
    base = Path(m.repo_root).resolve()
    seen: set[str] = set()
    for frozen in m.profile_files:
        source = Path(frozen.path)
        if not source.is_absolute():
            source = base / source
        name_key = source.name.casefold()
        if name_key in seen:
            raise HarnessError("HARNESS_MANIFEST_INVALID", f"duplicate profile name: {source.name}")
        seen.add(name_key)
        try:
            data = source.read_bytes()
        except OSError as exc:
            raise HarnessError("HARNESS_MANIFEST_DRIFT", f"profile file missing: {frozen.path}") from exc
        if jsonio.sha256_bytes(data) != frozen.sha256:
            raise HarnessError("HARNESS_MANIFEST_DRIFT", f"profile sha256 mismatch: {frozen.path}")
        try:
            (destination / source.name).write_bytes(data)
        except OSError as exc:
            raise HarnessError("HARNESS_MANIFEST_INVALID", "profile could not be copied into instance") from exc


def _verify_l15(inst: Instance) -> list[str]:
    violations: list[str] = []
    if os.path.lexists(str(inst.root / "state" / "state.json")):
        violations.append("state.json present")
    if _has_files(inst.root / "wal"):
        violations.append("wal not empty")
    if any(_run_dir_has_entries(path) for path in _run_dirs(inst)):
        violations.append("run dir not empty")
    return violations


def _run_dirs(inst: Instance) -> list[Path]:
    candidates = [inst.root / "run"]
    effective = inst.env.get("SERIALWRAP_RUN_DIR")
    if effective:
        candidates.append(Path(effective))
    result: list[Path] = []
    seen: set[str] = set()
    for path in candidates:
        key = str(path)
        if key not in seen:
            seen.add(key)
            result.append(path)
    return result


def _has_files(directory: Path) -> bool:
    if not directory.is_dir():
        return False
    try:
        return any(path.is_file() or path.is_symlink() for path in directory.rglob("*"))
    except OSError:
        return True


def _run_dir_has_entries(directory: Path) -> bool:
    if not directory.exists():
        return False
    if directory.is_symlink() or not directory.is_dir():
        return True
    try:
        for child in directory.iterdir():
            if child.name == "dev" and child.is_dir() and not child.is_symlink():
                continue
            return True
    except OSError:
        return True
    return False


def _verify_hardware(
    m: AbManifest,
    inst: Instance,
    side: AbSide,
    *,
    run: Runner,
    clock: Callable[[], float],
    sleep: Callable[[float], None],
    state_dir: Path | None,
) -> list[str]:
    if not _valid_endpoint(m.endpoint):
        raise HarnessError("HARNESS_MANIFEST_INVALID", "endpoint is required for hardware verification")
    boards = tuple(m.dut.boards)
    if any(not isinstance(board, str) or not board.strip() for board in boards):
        raise HarnessError("HARNESS_MANIFEST_INVALID", "DUT board name is empty or invalid")

    values = _template_values(m, inst, side)
    try:
        reset_argv = ab_manifest.render_argv(m.dut.reset_argv, values)
        fingerprint_argv = ab_manifest.render_argv(m.dut.fingerprint_argv, values)
        session_argv = [str(side.cli_exe), "--endpoint", m.endpoint, "session", "list"]
        expected = _compile_expected(m.dut.expected_fingerprint)
    except HarnessError:
        raise
    except (AttributeError, KeyError, TypeError, ValueError) as exc:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "hardware command configuration is invalid") from exc

    missing: list[str] = []
    if not reset_argv:
        missing.append("dut reset not configured")
    if not fingerprint_argv or not expected:
        missing.append("dut fingerprint not configured")
    if missing:
        return missing

    env = dict(inst.env)
    try:
        reset_result = run(reset_argv, env=env, timeout=_RESET_TIMEOUT_S)
    except OSError as exc:
        return [f"dut reset failed: {type(exc).__name__}"]
    if reset_result.timed_out:
        return ["dut reset timed out"]
    if reset_result.rc != 0:
        return [f"dut reset failed rc={reset_result.rc}"]

    not_ready = _wait_for_ready(
        run,
        session_argv,
        env=env,
        boards=boards,
        clock=clock,
        sleep=sleep,
    )
    if not_ready:
        return [*(f"board not READY: {board}" for board in not_ready), "dut not ready after reset"]

    violations: list[str] = []
    try:
        fingerprint_result, fingerprint_doc = proc.run_json(
            run,
            fingerprint_argv,
            env=env,
            timeout=_QUERY_TIMEOUT_S,
        )
    except OSError:
        fingerprint_result, fingerprint_doc = None, None
    if (fingerprint_result is None or fingerprint_result.timed_out or fingerprint_result.rc != 0
            or fingerprint_doc is None):
        violations.append("fingerprint unavailable")
    else:
        for key, pattern in expected.items():
            value = fingerprint_doc.get(key)
            if not isinstance(value, str) or pattern.fullmatch(value) is None:
                violations.append(f"fingerprint mismatch: {key}")

    state_violation = _state_violation(inst.env, state_dir)
    if state_violation is not None:
        violations.append(state_violation)
    return violations


def _template_values(m: AbManifest, inst: Instance, side: AbSide) -> dict[str, str]:
    return {
        "cli_exe": str(side.cli_exe),
        "daemon_exe": str(side.daemon_exe),
        "bundle_dir": str(side.bundle_dir),
        "report_dir": str(inst.report_dir),
        "instance_dir": str(inst.root),
        "seed": str(m.seed),
        "side": side.label,
        "round": str(inst.round),
        "endpoint": m.endpoint or "",
        "out_dir": str(inst.root.parent),
        "repo_root": str(m.repo_root),
    }


def _compile_expected(expected: Mapping[str, str]) -> dict[str, re.Pattern[str]]:
    if not isinstance(expected, Mapping):
        raise HarnessError("HARNESS_MANIFEST_INVALID", "expected fingerprint must be an object")
    compiled: dict[str, re.Pattern[str]] = {}
    for key in sorted(expected):
        pattern = expected[key]
        if not isinstance(key, str) or not isinstance(pattern, str):
            raise HarnessError("HARNESS_MANIFEST_INVALID", "fingerprint keys and patterns must be strings")
        try:
            compiled[key] = re.compile(pattern, re.ASCII)
        except re.error as exc:
            raise HarnessError("HARNESS_MANIFEST_INVALID", f"invalid fingerprint pattern for {key}") from exc
    return compiled


def _wait_for_ready(
    run: Runner,
    argv: list[str],
    *,
    env: Mapping[str, str],
    boards: tuple[str, ...],
    clock: Callable[[], float],
    sleep: Callable[[float], None],
) -> list[str]:
    started = clock()
    deadline = started + READY_TIMEOUT_S
    last_not_ready = list(boards)
    max_polls = int(READY_TIMEOUT_S / READY_POLL_S) + 1
    for _ in range(max_polls):
        remaining = deadline - clock()
        if remaining <= 0:
            break
        timeout = min(_QUERY_TIMEOUT_S, remaining)
        try:
            result, document = proc.run_json(run, argv, env=env, timeout=timeout)
        except OSError:
            result, document = None, None
        if (result is not None and not result.timed_out and result.rc == 0 and document is not None
                and document.get("ok") is True):
            last_not_ready = _not_ready_boards(document, boards)
            if not last_not_ready:
                return []
        else:
            last_not_ready = list(boards)

        remaining = deadline - clock()
        if remaining <= 0:
            break
        sleep(min(READY_POLL_S, remaining))
    return last_not_ready


def _not_ready_boards(document: Mapping[str, Any], boards: tuple[str, ...]) -> list[str]:
    rows = document.get("sessions")
    if not isinstance(rows, list):
        return list(boards)
    found: dict[str, list[Any]] = {board: [] for board in boards}
    for row in rows:
        if not isinstance(row, dict):
            continue
        com = row.get("com")
        if isinstance(com, str) and com in found:
            found[com].append(row.get("state"))
    return [board for board in boards if len(found[board]) != 1 or found[board][0] != "READY"]


def _state_violation(env: Mapping[str, str], state_dir: Path | None) -> str | None:
    directory = _resolve_state_dir(env, state_dir)
    if directory is None:
        return "state dir unknown"
    path = directory / "state.json"
    if not os.path.lexists(str(path)):
        return None
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, ValueError, RecursionError, TypeError):
        return "state unreadable"
    if not isinstance(document, dict):
        return "state unreadable"
    if "bindings" not in document:
        bindings: Any = {}
    else:
        bindings = document["bindings"]
    if not isinstance(bindings, dict):
        return "state unreadable"
    return "state polluted" if _has_pollution_sentinel(bindings) else None


def _resolve_state_dir(env: Mapping[str, str], state_dir: Path | None) -> Path | None:
    if state_dir is not None:
        try:
            return Path(state_dir)
        except (TypeError, ValueError):
            return None
    configured = env.get("SERIALWRAP_STATE_DIR")
    if isinstance(configured, str) and configured:
        return Path(configured)
    xdg = env.get("XDG_STATE_HOME")
    if isinstance(xdg, str) and xdg:
        return Path(xdg) / "serialwrap"
    home = env.get("HOME")
    if isinstance(home, str) and home:
        return Path(home) / ".local" / "state" / "serialwrap"
    return None


def _has_pollution_sentinel(value: Any) -> bool:
    if isinstance(value, str):
        folded = value.casefold()
        return "/tmp/" in value or "sw-pytest-iso-" in value or "\\temp\\" in folded
    if isinstance(value, Mapping):
        return any(_has_pollution_sentinel(key) or _has_pollution_sentinel(item)
                   for key, item in value.items())
    if isinstance(value, (list, tuple)):
        return any(_has_pollution_sentinel(item) for item in value)
    return False


def _cleanup_run_dir(root: Path, env: Mapping[str, str]) -> list[str]:
    record = root / _RUN_DIR_RECORD
    configured = env.get("SERIALWRAP_RUN_DIR")
    if not os.path.lexists(str(record)):
        # l2／l3 沿用 bench 的 RUN_DIR，沒有 T5 的 profile 目錄或記錄檔，不由此處清理。
        isolated = env.get("SERIALWRAP_PROFILE_DIR") == str(root / "profiles")
        if not isolated:
            return []
        if not isinstance(configured, str) or not configured:
            return ["run dir cleanup failed"]
        return ["run dir cleanup failed"] if os.path.lexists(configured) else []
    if not isinstance(configured, str) or not configured:
        return ["run dir cleanup failed"]
    if record.is_symlink() or not record.is_file():
        return ["run dir cleanup failed"]
    try:
        recorded = record.read_text(encoding="utf-8")
    except (OSError, UnicodeError, ValueError):
        return ["run dir cleanup failed"]
    if recorded != configured:
        return ["run dir cleanup failed"]

    target = Path(configured)
    if not os.path.lexists(str(target)):
        return []
    if (target.is_symlink() or not target.is_dir() or target.parent != _SHORT_TMP
            or not target.name.startswith(_RUN_DIR_PREFIX)):
        return ["run dir cleanup failed"]
    try:
        shutil.rmtree(target)
    except OSError:
        return ["run dir cleanup failed"]
    return []


def _remove_created_run_dir(path: Path) -> None:
    """fresh_instance 失敗時只移除本次 mkdtemp 回傳的安全目錄。"""
    if (path.parent != _SHORT_TMP or not path.name.startswith(_RUN_DIR_PREFIX)
            or path.is_symlink() or not path.is_dir()):
        return
    try:
        shutil.rmtree(path)
    except OSError:
        pass
