"""Stage 3 A/B 實例隔離、artifact 選定與 DUT 狀態檢查。"""

from __future__ import annotations

import errno
import json
import math
import os
import re
import shutil
import stat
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

_FS_OS = os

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
_STATE_JSON_MAX_BYTES = 16 * 1024 * 1024
_TREE_PATH_LIMIT = 2048
_ENV_MISSING = object()
_ENV_AMBIGUOUS = object()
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
# 保留前綴清單與各 gate 的來源見 plan 10 Task 5；避免 A/B label 誤觸既有 gate 範圍判斷。
_RESERVED_RUN_SLUG_RE = re.compile(r"^(?:(?:1a|1b|p7|linux)(?:-|$)|s2[0-9])")


@dataclass(frozen=True)
class Instance:
    """單側的一次性實例；env 唯讀，且不進入 repr。"""

    side: str
    round: int
    root: Path
    env: Mapping[str, str] = field(repr=False)
    report_dir: Path
    run_dir_identity: tuple[int, int] | None = field(default=None, repr=False)


def side_env(base_env: Mapping[str, str], *, side: str, round: int) -> dict[str, str]:
    """複製基礎環境並加入本次 A/B 側別標記。"""
    result = dict(base_env)
    _set_env(result, {"SW_STAGE3_SIDE": side, "SW_STAGE3_ROUND": str(round)})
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
    if _RESERVED_RUN_SLUG_RE.match(run_slug) is not None:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "run slug uses a reserved prefix")
    label = f"{implementation}-{run_slug}-{side.label.lower()}"
    if _AB_LABEL_RE.fullmatch(label) is None:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "run id cannot form an A/B label")
    return {
        "SERIALWRAP_CLI_EXE": str(side.cli_exe),
        "SERIALWRAP_DAEMON_EXE": str(side.daemon_exe),
        "SERIALWRAP_AB_LABEL": label,
    }


def _set_env(env: dict[str, str], values: Mapping[str, str]) -> None:
    """以大小寫不敏感的鍵名覆寫 T5 管理的環境變數。"""
    for key, value in values.items():
        folded = key.casefold()
        for existing in tuple(env):
            if isinstance(existing, str) and existing.casefold() == folded:
                del env[existing]
        env[key] = value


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
        env_base = {key: value for key, value in inherited.items() if not key.upper().startswith("SERIALWRAP_")}
    else:
        popped = {key.upper() for key in POPPED_KEYS}
        env_base = {key: value for key, value in inherited.items() if key.upper() not in popped}
    env = side_env(env_base, side=side.label, round=round)
    _set_env(env, artifact_env(m, side))

    run_dir: Path | None = None
    run_dir_identity: tuple[int, int] | None = None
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
            _set_env(env, _isolated_paths(root))
            if os.name == "nt":
                run_dir = root / "run"
            else:
                created = tempfile.mkdtemp(prefix="sw-ab-", dir="/tmp")
                run_dir = Path(created)
                metadata = os.lstat(created)
                run_dir_identity = (metadata.st_dev, metadata.st_ino)
                os.chmod(str(run_dir), 0o700)
                (root / _RUN_DIR_RECORD).write_text(str(run_dir), encoding="utf-8")
            _set_env(env, {
                "SERIALWRAP_RUN_DIR": str(run_dir),
                "SERIALWRAP_PROFILE_DIR": str(root / "profiles"),
                "SERIALWRAP_DATA_DIR": str(root / "data"),
                "SERIALWRAP_TTYMCU_PATH": str(root / "run" / "dev" / "ttyMCU"),
                "SERIALWRAP_EVENTS_LOG_PATH": str(root / "events" / "events.ndjson"),
                "SERIALWRAP_INSTALL_ROOT": str(root / "install"),
                "SERIALWRAP_TEST_SYSTEM_CONFIG_PATH": str(root / "config" / "system-config.yaml"),
            })
            daemon_env_file = root / "config" / "daemon.env"
            daemon_env_file.write_bytes(b"")
            _set_env(env, {"SERIALWRAP_DAEMON_ENV_FILE": str(daemon_env_file)})
            if allowlist_value is not None:
                _set_env(env, {"SERIALWRAP_TEST_DEVICE_ALLOWLIST": allowlist_value})
            _copy_profiles(m, root / "profiles")
    except HarnessError as exc:
        if run_dir is not None and os.name != "nt":
            if not _remove_created_run_dir(run_dir, run_dir_identity):
                detail = f"{exc.detail}; run dir cleanup failed" if exc.detail else "run dir cleanup failed"
                raise HarnessError(exc.code, detail) from exc
        raise
    except OSError as exc:
        cleanup_failed = (
            run_dir is not None
            and os.name != "nt"
            and not _remove_created_run_dir(run_dir, run_dir_identity)
        )
        detail = "instance setup failed"
        if cleanup_failed:
            detail += "; run dir cleanup failed"
        raise HarnessError("HARNESS_DUT_NOT_CLEAN", detail) from exc
    except BaseException as exc:
        if (run_dir is not None and os.name != "nt"
                and not _remove_created_run_dir(run_dir, run_dir_identity)):
            raise HarnessError(
                "HARNESS_DUT_NOT_CLEAN",
                "instance setup failed; run dir cleanup failed",
            ) from exc
        raise

    return Instance(
        side=side.label,
        round=round,
        root=root,
        env=MappingProxyType(dict(env)),
        report_dir=report_dir,
        run_dir_identity=run_dir_identity,
    )


def verify_clean(
    m: AbManifest,
    inst: Instance,
    side: AbSide,
    *,
    run: Runner = run_cmd,
    clock: Callable[[], float] = time.monotonic,
    sleep: Callable[[float], None] = time.sleep,
    state_dir: Path | str | None = None,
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
    try:
        return _cleanup_run_dir(inst.root, inst.env, inst.run_dir_identity)
    except Exception:
        return ["run dir cleanup failed"]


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
    try:
        os.lstat(str(inst.root / "state" / "state.json"))
    except FileNotFoundError:
        pass
    except Exception:
        violations.append("state unreadable")
    else:
        violations.append("state.json present")

    try:
        wal_has_files = _has_files(inst.root / "wal")
    except Exception:
        violations.append("wal unreadable")
    else:
        if wal_has_files:
            violations.append("wal not empty")

    try:
        run_dirs = _run_dirs(inst)
    except Exception:
        violations.append("run dir unreadable")
    else:
        for path in run_dirs:
            try:
                run_violation = _run_dir_violation(path)
            except Exception:
                run_violation = "run dir unreadable"
            if run_violation is not None:
                violations.append(run_violation)
                break
    return violations


def _is_enoent(exc: OSError) -> bool:
    return isinstance(exc, FileNotFoundError) or exc.errno == errno.ENOENT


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


def _has_files(directory: Path, *, root: bool = True) -> bool:
    """以明確 stack 完整檢查 WAL 樹；非目錄項目含 symlink，且不跟隨。"""
    try:
        metadata = os.lstat(str(directory))
    except OSError as exc:
        if root and _is_enoent(exc):
            return False
        raise
    if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
        raise NotADirectoryError(errno.ENOTDIR, "WAL root is not a real directory", str(directory))

    root_fd: int | None = None
    frames: list[dict[str, Any]] = []
    # close 回錯時 fd 已釋放；先記下，全部 fd 收尾後再拋出，使 WAL 判為 unreadable。
    close_errors: list[OSError] = []
    try:
        if os.name == "posix":
            root_fd = os.open(str(directory), _directory_open_flags())
            if not stat.S_ISDIR(os.fstat(root_fd).st_mode):
                raise NotADirectoryError(errno.ENOTDIR, "WAL root is not a real directory", str(directory))

        # 深層樹的路徑字串會超過作業系統限制；超過安全長度後以相對 fd
        # 走訪。每 64 層保留一個目錄 fd，兼顧深度與檔案描述符上限。
        frames.append({
            "path": str(directory), "parts": (), "fd": root_fd,
            "owns_fd": False, "entries": None, "index": 0,
        })
        has_non_directory = False
        while frames:
            frame = frames[-1]
            parts = frame["parts"]
            if frame["entries"] is None:
                scan_fd = frame["fd"]
                close_scan_fd = False
                if scan_fd is None and os.name == "posix":
                    anchor = next(candidate for candidate in reversed(frames) if candidate["fd"] is not None)
                    scan_fd = _open_directory_from_fd(
                        anchor["fd"], parts[len(anchor["parts"]):], close_errors,
                    )
                    close_scan_fd = True
                try:
                    target = frame["path"] if frame["path"] is not None else scan_fd
                    if target is None:
                        raise OSError("WAL directory has no path or POSIX anchor fd")
                    with os.scandir(target) as entries:
                        frame["entries"] = [
                            (entry.name, entry.is_dir(follow_symlinks=False))
                            for entry in entries
                        ]
                finally:
                    if close_scan_fd:
                        _close_fd(scan_fd, close_errors)

            if frame["index"] >= len(frame["entries"]):
                completed = frames[-1]
                _close_frame_fd(completed, close_errors)
                frames.pop()
                continue

            name, is_directory = frame["entries"][frame["index"]]
            frame["index"] += 1
            if not is_directory:
                # 即使已看到檔案，也繼續完成整棵樹的走訪；後續 I/O
                # 錯誤必須回報 unreadable，不能以局部結果判乾淨。
                has_non_directory = True
                continue

            child_parts = parts + (name,)
            current_path = frame["path"]
            child_path = None
            if current_path is not None:
                candidate_path = os.path.join(current_path, name)
                if os.name != "posix" or len(candidate_path) < _TREE_PATH_LIMIT:
                    child_path = candidate_path

            child_fd: int | None = None
            if os.name == "posix" and len(child_parts) % 64 == 0:
                anchor = next(candidate for candidate in reversed(frames) if candidate["fd"] is not None)
                child_fd = _open_directory_from_fd(
                    anchor["fd"], child_parts[len(anchor["parts"]):], close_errors,
                )
            frames.append({
                "path": child_path, "parts": child_parts, "fd": child_fd,
                "owns_fd": child_fd is not None, "entries": None, "index": 0,
            })
    finally:
        _close_owned_frame_fds(frames, close_errors)
        _close_fd(root_fd, close_errors)
    if close_errors:
        raise close_errors[0]
    return has_non_directory


def _directory_open_flags() -> int:
    """回傳 POSIX 目錄 fd 開啟旗標，禁止跟隨最後一段 symlink。"""
    return os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0)


def _close_fd(fd: int | None, errors: list[OSError] | None = None) -> None:
    """每個 fd 只關一次；close 回錯時 fd 已釋放，不重試。

    `errors` 不為 None 時記下錯誤，由呼叫端在全部 fd 收尾後拋出；
    已有主要例外的收尾路徑傳 None，不覆蓋主要例外。
    """
    if fd is None:
        return
    try:
        os.close(fd)
    except OSError as exc:
        if errors is not None:
            errors.append(exc)


def _close_frame_fd(frame: dict[str, Any], errors: list[OSError] | None = None) -> None:
    """釋放 frame 擁有的 fd，先清除所有權以免錯誤收尾重複關閉。"""
    if not frame["owns_fd"]:
        return
    fd = frame["fd"]
    frame["fd"] = None
    frame["owns_fd"] = False
    _close_fd(fd, errors)


def _close_owned_frame_fds(frames: list[dict[str, Any]], errors: list[OSError] | None = None) -> None:
    """逆序關閉仍由 stack frame 擁有的 fd。"""
    for frame in reversed(frames):
        _close_frame_fd(frame, errors)


def _open_directory_from_fd(
    root_fd: int, parts: tuple[str, ...], close_errors: list[OSError] | None = None,
) -> int:
    """從可信根 fd 以單一暫存 fd 逐段開啟相對目錄。

    每段先把所有權交給新開的 fd，再關閉上一段；close 回錯時 fd 已釋放，
    不重試，錯誤記入 `close_errors` 由走訪端回報。`close_errors` 為 None 時
    close 錯誤直接拋出。任何失敗只收尾目前持有的那一個 fd。
    """
    errors: list[OSError] = [] if close_errors is None else close_errors
    current_fd = os.dup(root_fd)
    try:
        for component in parts:
            next_fd = os.open(component, _directory_open_flags(), dir_fd=current_fd)
            previous_fd, current_fd = current_fd, next_fd
            _close_fd(previous_fd, errors)
        if close_errors is None and errors:
            raise errors[0]
        return current_fd
    except BaseException:
        _close_fd(current_fd)
        raise


def _run_dir_violation(directory: Path) -> str | None:
    try:
        metadata = os.lstat(str(directory))
    except OSError as exc:
        if _is_enoent(exc):
            return None
        return "run dir unreadable"
    if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
        return "run dir unreadable"

    run_not_empty = False
    try:
        with os.scandir(str(directory)) as entries:
            for entry in entries:
                if entry.name != "dev":
                    run_not_empty = True
                    continue
                if not entry.is_dir(follow_symlinks=False):
                    run_not_empty = True
                    continue
                # dev/ 是唯一例外，但只能是空的真目錄；完全列舉以免
                # 在發生 OSError 時用局部結果回報為乾淨或不乾淨。
                with os.scandir(entry.path) as dev_entries:
                    for _ in dev_entries:
                        run_not_empty = True
    except Exception:
        return "run dir unreadable"
    return "run dir not empty" if run_not_empty else None


def _verify_hardware(
    m: AbManifest,
    inst: Instance,
    side: AbSide,
    *,
    run: Runner,
    clock: Callable[[], float],
    sleep: Callable[[float], None],
    state_dir: Path | str | None,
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
        if not math.isfinite(remaining) or remaining <= 0:
            break
        timeout = min(_QUERY_TIMEOUT_S, remaining)
        if not math.isfinite(timeout) or timeout <= 0:
            break
        try:
            result, document = proc.run_json(run, argv, env=env, timeout=timeout)
        except OSError:
            result, document = None, None
        now = clock()
        if now > deadline:
            break
        if (result is not None and not result.timed_out and result.rc == 0 and document is not None
                and document.get("ok") is True):
            last_not_ready = _not_ready_boards(document, boards)
            if not last_not_ready:
                return []
        else:
            last_not_ready = list(boards)

        remaining = deadline - now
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


def _state_violation(env: Mapping[str, str], state_dir: Path | str | None) -> str | None:
    try:
        directory = _resolve_state_dir(env, state_dir)
        if directory is None:
            return "state dir unknown"
        path = directory / "state.json"
        try:
            os.lstat(str(path))
        except FileNotFoundError:
            return None
        except Exception:
            return "state unreadable"

        # lstat 已確認路徑項目存在；stat 跟隨 symlink，但懸空 symlink
        # 在這裡仍是 unreadable，而不是「state.json 不存在」。
        try:
            metadata = _FS_OS.stat(str(path))
        except Exception:
            return "state unreadable"
        if not stat.S_ISREG(metadata.st_mode):
            return "state unreadable"

        fd: int | None = None
        try:
            fd = _FS_OS.open(str(path), _FS_OS.O_RDONLY | getattr(_FS_OS, "O_NONBLOCK", 0))
            opened_metadata = _FS_OS.fstat(fd)
            if not stat.S_ISREG(opened_metadata.st_mode):
                return "state unreadable"
            with _FS_OS.fdopen(fd, "rb") as state_file:
                fd = None
                raw = state_file.read(_STATE_JSON_MAX_BYTES + 1)
            if len(raw) > _STATE_JSON_MAX_BYTES:
                return "state unreadable"
            document = json.loads(raw.decode("utf-8"))
        finally:
            if fd is not None:
                try:
                    _FS_OS.close(fd)
                except OSError:
                    pass
    except Exception:
        return "state unreadable"

    if not isinstance(document, dict):
        return "state unreadable"
    bindings: Any = document.get("bindings", {})
    if not isinstance(bindings, dict):
        return "state unreadable"
    try:
        polluted = _has_pollution_sentinel(bindings)
    except Exception:
        return "state unreadable"
    return "state polluted" if polluted else None


def _resolve_state_dir(env: Mapping[str, str], state_dir: Path | str | None) -> Path | None:
    selected: str | None = None
    if state_dir is not None:
        try:
            configured = str(state_dir).strip()
        except (TypeError, ValueError):
            return None
        if configured:
            selected = configured

    if selected is None:
        configured = _state_env_value(env, "SERIALWRAP_STATE_DIR")
        if configured is _ENV_AMBIGUOUS:
            return None
        if isinstance(configured, str) and configured.strip():
            # 比照 sw_core.constants._env_path：空白用於判斷未設定，但採用原值。
            selected = configured
    if selected is None:
        xdg = _state_env_value(env, "XDG_STATE_HOME")
        if xdg is _ENV_AMBIGUOUS:
            return None
        if isinstance(xdg, str) and xdg:
            selected = str(Path(xdg) / "serialwrap")
    if selected is None:
        selected = "~/.local/state/serialwrap"

    if selected.startswith("~"):
        separators = ("/", "\\") if os.name == "nt" else ("/",)
        if selected != "~" and selected[1] not in separators:
            return None
        home = _state_home(env)
        if not home:
            return None
        selected = home + selected[1:]

    try:
        directory = Path(selected)
        return directory if directory.is_absolute() else None
    except (TypeError, ValueError):
        return None


def _state_home(env: Mapping[str, str]) -> str | None:
    """讀取依執行主機決定的家目錄，只查詢該側 env。"""
    if os.name == "nt":
        userprofile = _state_env_value(env, "USERPROFILE")
        if userprofile is _ENV_AMBIGUOUS:
            return None
        if isinstance(userprofile, str) and userprofile:
            return userprofile
        drive = _state_env_value(env, "HOMEDRIVE")
        homepath = _state_env_value(env, "HOMEPATH")
        if drive is _ENV_AMBIGUOUS or homepath is _ENV_AMBIGUOUS:
            return None
        if isinstance(drive, str) and isinstance(homepath, str):
            combined = drive + homepath
            return combined or None
        return None

    home = _state_env_value(env, "HOME")
    return home if isinstance(home, str) and home else None


def _state_env_value(env: Mapping[str, str], name: str) -> object:
    """依執行主機語意查詢 state 路徑來源與家目錄鍵。"""
    if os.name != "nt":
        return env.get(name, _ENV_MISSING)
    matches = [value for key, value in env.items() if isinstance(key, str) and key.upper() == name]
    if not matches:
        return _ENV_MISSING
    first = matches[0]
    if any(value != first for value in matches[1:]):
        return _ENV_AMBIGUOUS
    return first


def _has_pollution_sentinel(value: Any) -> bool:
    stack = [value]
    polluted = False
    while stack:
        current = stack.pop()
        if isinstance(current, str):
            folded = current.casefold()
            if "/tmp/" in current or "sw-pytest-iso-" in current or "\\temp\\" in folded:
                polluted = True
        elif isinstance(current, Mapping):
            for key, item in current.items():
                stack.append(key)
                stack.append(item)
        elif isinstance(current, (list, tuple)):
            stack.extend(current)
    return polluted


def _cleanup_run_dir(
    root: Path,
    env: Mapping[str, str],
    run_dir_identity: tuple[int, int] | None,
) -> list[str]:
    record = root / _RUN_DIR_RECORD
    configured = env.get("SERIALWRAP_RUN_DIR")
    try:
        record_metadata = os.lstat(str(record))
    except FileNotFoundError:
        # l2／l3 沿用 bench 的 RUN_DIR，沒有 T5 的 profile 目錄或記錄檔，不由此處清理。
        isolated = env.get("SERIALWRAP_PROFILE_DIR") == str(root / "profiles")
        if not isolated:
            return []
        if not isinstance(configured, str) or not configured:
            return ["run dir cleanup failed"]
        try:
            os.lstat(configured)
        except FileNotFoundError:
            return []
        except OSError:
            return ["run dir cleanup failed"]
        return ["run dir cleanup failed"]
    except OSError:
        return ["run dir cleanup failed"]
    if not isinstance(configured, str) or not configured:
        return ["run dir cleanup failed"]
    if not stat.S_ISREG(record_metadata.st_mode):
        return ["run dir cleanup failed"]
    try:
        recorded = record.read_text(encoding="utf-8")
    except (OSError, UnicodeError, ValueError):
        return ["run dir cleanup failed"]
    if recorded != configured:
        return ["run dir cleanup failed"]

    target = Path(configured)
    try:
        target_metadata = os.lstat(str(target))
    except FileNotFoundError:
        return []
    except OSError:
        return ["run dir cleanup failed"]
    if (not stat.S_ISDIR(target_metadata.st_mode) or target.parent != _SHORT_TMP
            or not target.name.startswith(_RUN_DIR_PREFIX)):
        return ["run dir cleanup failed"]
    try:
        current_metadata = os.lstat(str(target))
    except OSError:
        return ["run dir cleanup failed"]
    if (run_dir_identity is None
            or (current_metadata.st_dev, current_metadata.st_ino) != run_dir_identity):
        return ["run dir cleanup failed"]
    if not _delete_run_dir(target):
        return ["run dir cleanup failed"]
    return []


def _delete_run_dir(path: Path) -> bool:
    """先用 rmtree 清理；只有遞迴深度不足時才改用迭代刪除。"""
    try:
        try:
            shutil.rmtree(path)
        except RecursionError:
            _iterative_rmtree(path)
    except Exception:
        return False
    try:
        os.lstat(str(path))
    except FileNotFoundError:
        return True
    except Exception:
        return False
    return False


def _iterative_rmtree(path: Path) -> None:
    """以明確 stack 後序刪除樹，不跟隨 symlink，也不依賴 Python 遞迴。"""
    try:
        metadata = os.lstat(str(path))
    except FileNotFoundError:
        return
    if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
        os.unlink(str(path))
        return

    if os.name == "posix":
        root_fd = os.open(str(path), _directory_open_flags())
        frames: list[dict[str, Any]] = []
        # 同 `_has_files`：close 錯誤記下，全部 fd 收尾後拋出，使清理判為失敗。
        close_errors: list[OSError] = []
        try:
            if not stat.S_ISDIR(os.fstat(root_fd).st_mode):
                raise NotADirectoryError(errno.ENOTDIR, "run dir is not a directory", str(path))
            frames.append({
                "parts": (), "fd": root_fd, "owns_fd": False,
                "entries": None, "index": 0,
            })
            while frames:
                frame = frames[-1]
                parts = frame["parts"]
                if frame["entries"] is None:
                    scan_fd = frame["fd"]
                    close_scan_fd = False
                    if scan_fd is None:
                        anchor = next(candidate for candidate in reversed(frames) if candidate["fd"] is not None)
                        scan_fd = _open_directory_from_fd(
                            anchor["fd"], parts[len(anchor["parts"]):], close_errors,
                        )
                        close_scan_fd = True
                    try:
                        with os.scandir(scan_fd) as entries:
                            child_directories: list[str] = []
                            for entry in entries:
                                if entry.is_dir(follow_symlinks=False):
                                    child_directories.append(entry.name)
                                else:
                                    os.unlink(entry.name, dir_fd=scan_fd)
                        frame["entries"] = child_directories
                    finally:
                        if close_scan_fd:
                            _close_fd(scan_fd, close_errors)

                if frame["index"] >= len(frame["entries"]):
                    completed = frames[-1]
                    _close_frame_fd(completed, close_errors)
                    frames.pop()
                    completed_parts = completed["parts"]
                    if completed_parts:
                        anchor = next(candidate for candidate in reversed(frames) if candidate["fd"] is not None)
                        parent_fd = _open_directory_from_fd(
                            anchor["fd"], completed_parts[:-1][len(anchor["parts"]):], close_errors,
                        )
                        try:
                            os.rmdir(completed_parts[-1], dir_fd=parent_fd)
                        finally:
                            _close_fd(parent_fd, close_errors)
                    continue

                name = frame["entries"][frame["index"]]
                frame["index"] += 1
                child_parts = parts + (name,)
                child_fd: int | None = None
                if len(child_parts) % 64 == 0:
                    anchor = next(candidate for candidate in reversed(frames) if candidate["fd"] is not None)
                    child_fd = _open_directory_from_fd(
                        anchor["fd"], child_parts[len(anchor["parts"]):], close_errors,
                    )
                frames.append({
                    "parts": child_parts, "fd": child_fd,
                    "owns_fd": child_fd is not None, "entries": None, "index": 0,
                })
        finally:
            _close_owned_frame_fds(frames, close_errors)
            _close_fd(root_fd, close_errors)
        if close_errors:
            raise close_errors[0]
        os.rmdir(str(path))
        return

    stack_paths: list[tuple[Path, bool]] = [(path, False)]
    while stack_paths:
        current, post_order = stack_paths.pop()
        if post_order:
            os.rmdir(str(current))
            continue
        current_metadata = os.lstat(str(current))
        if stat.S_ISLNK(current_metadata.st_mode) or not stat.S_ISDIR(current_metadata.st_mode):
            os.unlink(str(current))
            continue
        with os.scandir(str(current)) as entries:
            children = [(entry.path, entry.is_dir(follow_symlinks=False)) for entry in entries]
        stack_paths.append((current, True))
        for child, is_directory in reversed(children):
            stack_paths.append((Path(child), False))


def _remove_created_run_dir(path: Path, run_dir_identity: tuple[int, int] | None) -> bool:
    """fresh_instance 失敗時只移除本次 mkdtemp 回傳的安全目錄。"""
    try:
        if path.parent != _SHORT_TMP or not path.name.startswith(_RUN_DIR_PREFIX):
            return False
        try:
            metadata = os.lstat(str(path))
        except FileNotFoundError:
            return True
        except Exception:
            return False
        if not stat.S_ISDIR(metadata.st_mode):
            return False
        if run_dir_identity is None or (metadata.st_dev, metadata.st_ino) != run_dir_identity:
            return False
        return _delete_run_dir(path)
    except Exception:
        return False
