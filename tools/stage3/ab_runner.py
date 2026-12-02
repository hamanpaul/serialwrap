"""依序執行 Stage 3 L1.5 凍結 manifest 指定的 A/B 案例。"""

from __future__ import annotations

import hashlib
import json
import os
import platform
import re
import socket
import stat
import time
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Callable, Iterator, Mapping

from tools.stage3 import ab_diff, ab_manifest, ab_verdict, dut_state, jsonio, proc, release_check, suites
from tools.stage3.ab_manifest import AbManifest, AbSide
from tools.stage3.proc import Runner, Spawner, run_cmd
from tools.stage3.reason_codes import HarnessError
from tools.stage3.release_check import PreStopSnapshot, ReleaseProbe, ReleaseResult
from tools.stage3.suites import SuiteRun


VERDICT_PRECEDENCE: tuple[str, ...] = ("FAIL", "BASELINE_INVALID", "INFRA_ERROR", "ABORTED", "PASS")
_CAP_SYS_ADMIN = 1 << 21
_CASE_SET_PREFIXES = (
    "required case missing:",
    "unknown case:",
    "invariant not covered:",
    "required cases invalid:",
    "required cases lock sha256 mismatch:",
)
_AUTHORIZATION_PREFIXES = (
    "destructive case without authorization:",
    "authorization board not in dut:",
    "windows com0com instance without test_device_allowlist",
)


@dataclass(frozen=True)
class SideResult:
    label: str
    role: str
    round: int
    suite: SuiteRun | None
    identity_violations: tuple[str, ...]
    identity_verified: bool
    report_dir: Path
    clean_violations: tuple[str, ...]
    pre_stop: PreStopSnapshot | None
    release: ReleaseResult | None
    cleanup_violations: tuple[str, ...]
    started_at: str
    finished_at: str
    abort_code: str | None
    notes: tuple[str, ...] = ()
    release_error: str | None = None


@dataclass(frozen=True)
class RoundResult:
    round: int
    order: tuple[str, str]
    diff: dict | None
    verdict: str
    reason_code: str | None
    notes: tuple[str, ...]


@dataclass(frozen=True)
class AbRunResult:
    verdict: str
    reason_code: str | None
    manifest_sha256: str
    sides: tuple[SideResult, ...]
    rounds: tuple[RoundResult, ...]
    report_path: Path


@dataclass(frozen=True)
class HarnessIdentity:
    platform: str
    euid: int | None
    cap_eff: int | None


_EVENT_CONTEXT: ContextVar[tuple[int | None, str | None, str, int] | None] = ContextVar(
    "stage3_ab_event_context", default=None,
)
_EVENT_FIELDS = (
    "seq", "kind", "point", "round", "side", "attempt", "verdict", "reason_code",
    "stop", "cause_seq", "exception_type",
)


@dataclass(frozen=True)
class _Decision:
    verdict: str
    reason_code: str | None
    winner_seq: int
    reason_seq: int


@dataclass
class _EventJournal:
    """單一追加事件序列；停止狀態與候選嚴重度分開保存。"""

    events: list[dict[str, Any]]
    non_general: list[tuple[int, BaseException]]
    stop_run: bool = False
    block_sides: bool = False

    @classmethod
    def create(cls) -> "_EventJournal":
        return cls(events=[], non_general=[])

    def emit(
        self,
        point: str,
        *,
        kind: str,
        round: int | None = None,
        side: str | None = None,
        attempt: int = 1,
        verdict: str | None = None,
        reason_code: str | None = None,
        stop: str = "none",
        cause_seq: int | None = None,
        reason_use: str = "run_only",
        exception: BaseException | None = None,
    ) -> dict[str, Any]:
        seq = len(self.events) + 1
        row: dict[str, Any] = {
            "seq": seq,
            "kind": kind,
            "point": point,
            "round": round,
            "side": side,
            "attempt": attempt,
            "verdict": verdict,
            "reason_code": reason_code,
            "stop": stop,
            "cause_seq": cause_seq,
            "exception_type": type(exception).__name__ if exception is not None else None,
            "_reason_use": reason_use,
        }
        if isinstance(exception, SystemExit):
            code = exception.code
            if code is None or (isinstance(code, int) and not isinstance(code, bool)):
                row["exit_code"] = code
        if exception is not None and not isinstance(exception, Exception):
            self.non_general.append((seq, exception))
        self.events.append(row)
        if stop in {"block_sides", "stop_run"}:
            self.block_sides = True
        if stop == "stop_run":
            self.stop_run = True
        return row

    def public_events(self) -> list[dict[str, Any]]:
        return [
            {key: event[key] for key in (*_EVENT_FIELDS, "exit_code") if key in event}
            for event in self.events
        ]

    @property
    def first_non_general(self) -> BaseException | None:
        return min(self.non_general, key=lambda item: item[0])[1] if self.non_general else None


@dataclass
class _SideProgress:
    label: str
    role: str
    round: int
    report_dir: Path
    suite: SuiteRun | None = None
    identity_violations: list[str] | None = None
    identity_verified: bool = False
    clean_violations: list[str] | None = None
    pre_stop: PreStopSnapshot | None = None
    release: ReleaseResult | None = None
    cleanup_violations: list[str] | None = None
    started_at: str = ""
    finished_at: str = ""
    abort_code: str | None = None
    notes: list[str] | None = None
    release_error: str | None = None
    instance: dut_state.Instance | None = None
    suite_entered: bool = False
    findings_collected: bool = False
    release_cause_seq: int | None = None

    def __post_init__(self) -> None:
        if self.identity_violations is None:
            self.identity_violations = []
        if self.clean_violations is None:
            self.clean_violations = []
        if self.cleanup_violations is None:
            self.cleanup_violations = []
        if self.notes is None:
            self.notes = []

    def abort(self, code: str | None, note: str | None = None) -> None:
        if self.abort_code is None and code is not None:
            self.abort_code = code
        if note:
            assert self.notes is not None
            self.notes.append(note)

    def result(self) -> SideResult:
        return SideResult(
            label=self.label,
            role=self.role,
            round=self.round,
            suite=self.suite,
            identity_violations=tuple(self.identity_violations or ()),
            identity_verified=self.identity_verified,
            report_dir=self.report_dir,
            clean_violations=tuple(self.clean_violations or ()),
            pre_stop=self.pre_stop,
            release=self.release,
            cleanup_violations=tuple(self.cleanup_violations or ()),
            started_at=self.started_at,
            finished_at=self.finished_at,
            abort_code=self.abort_code,
            notes=tuple(_unique(self.notes or ())),
            release_error=self.release_error,
        )


@dataclass
class _RoundProgress:
    round: int
    order: tuple[str, str]
    diff: dict[str, Any] | None = None
    result: RoundResult | None = None
    notes: list[str] | None = None
    completed: bool = False

    def __post_init__(self) -> None:
        if self.notes is None:
            self.notes = []


@dataclass
class _RunState:
    journal: _EventJournal
    sides: dict[tuple[int, str], _SideProgress]
    side_order: list[tuple[int, str]]
    rounds: list[_RoundProgress]
    notes: list[str]
    product_failures: list[dict[str, Any]]
    baseline_failures: list[dict[str, Any]]
    unverified_failures: list[dict[str, Any]]
    safety_violations: list[str]
    safety_findings: list[dict[str, Any]]

    @classmethod
    def create(cls) -> "_RunState":
        return cls(
            journal=_EventJournal.create(), sides={}, side_order=[], rounds=[], notes=[],
            product_failures=[], baseline_failures=[], unverified_failures=[],
            safety_violations=[], safety_findings=[],
        )

    def add_side(self, progress: _SideProgress) -> None:
        key = (progress.round, progress.label)
        if key not in self.sides:
            self.side_order.append(key)
        self.sides[key] = progress

    def side_results(self) -> list[SideResult]:
        return [self.sides[key].result() for key in self.side_order]


@contextmanager
def _event_scope(round: int | None, side: str | None, phase: str, attempt: int = 1) -> Iterator[None]:
    token = _EVENT_CONTEXT.set((round, side, phase, attempt))
    try:
        yield
    finally:
        _EVENT_CONTEXT.reset(token)


def _current_event_context() -> tuple[int | None, str | None, str, int] | None:
    """測試替身使用的穩定注入座標；不是候選來源。"""
    return _EVENT_CONTEXT.get()


def _emit_exception(
    state: _RunState,
    point: str,
    exc: BaseException,
    *,
    round: int | None = None,
    side: str | None = None,
    attempt: int = 1,
    general_reason: str,
    general_stop: str,
    reason_use: str,
    harness_reason: bool = False,
    side_progress: _SideProgress | None = None,
) -> dict[str, Any]:
    if isinstance(exc, KeyboardInterrupt):
        verdict, reason, stop = "ABORTED", "HARNESS_ABORTED", "stop_run"
        event_reason_use = "round_abort" if round is not None else reason_use
    elif not isinstance(exc, Exception):
        verdict, reason, stop = "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", "stop_run"
        event_reason_use = "round_abort" if round is not None else reason_use
    else:
        verdict = "INFRA_ERROR"
        reason = exc.code if harness_reason and isinstance(exc, HarnessError) else general_reason
        stop = "run_only" if general_stop == "none" else general_stop
        event_reason_use = reason_use
    event = state.journal.emit(
        point, kind="exception", round=round, side=side, attempt=attempt,
        verdict=verdict, reason_code=reason, stop=stop, reason_use=event_reason_use,
        exception=exc,
    )
    if side_progress is not None and stop in {"block_sides", "stop_run"}:
        side_progress.abort(reason, f"{point} raised {type(exc).__name__}")
    return event


def _emit_candidate(
    state: _RunState,
    point: str,
    verdict: str,
    reason_code: str | None,
    *,
    round: int | None = None,
    side: str | None = None,
    attempt: int = 1,
    stop: str = "run_only",
    reason_use: str = "run_only",
    kind: str = "value",
    cause_seq: int | None = None,
    side_progress: _SideProgress | None = None,
) -> dict[str, Any]:
    event = state.journal.emit(
        point, kind=kind, round=round, side=side, attempt=attempt,
        verdict=verdict, reason_code=reason_code, stop=stop,
        reason_use=reason_use, cause_seq=cause_seq,
    )
    if side_progress is not None and stop in {"block_sides", "stop_run"}:
        side_progress.abort(reason_code)
    return event


def _emit_observation(
    state: _RunState,
    point: str,
    *,
    round: int | None = None,
    side: str | None = None,
    attempt: int = 1,
    kind: str = "observation",
    cause_seq: int | None = None,
) -> dict[str, Any]:
    return state.journal.emit(
        point, kind=kind, round=round, side=side, attempt=attempt,
        stop="none", reason_use="run_only", cause_seq=cause_seq,
    )


def _call_dependency(
    state: _RunState,
    point: str,
    function: Callable[..., Any],
    *args: Any,
    round: int | None = None,
    side: str | None = None,
    attempt: int = 1,
    general_reason: str,
    general_stop: str,
    reason_use: str = "run_only",
    harness_reason: bool = False,
    side_progress: _SideProgress | None = None,
    record_success: bool = True,
    kwargs: Mapping[str, Any] | None = None,
) -> tuple[bool, Any, dict[str, Any] | None]:
    with _event_scope(round, side, point, attempt):
        try:
            value = function(*args, **dict(kwargs or {}))
        except BaseException as exc:  # noqa: BLE001 - 每個可觀測依賴邊界只在此配一次序號
            event = _emit_exception(
                state, point, exc, round=round, side=side, attempt=attempt,
                general_reason=general_reason, general_stop=general_stop,
                reason_use=reason_use, harness_reason=harness_reason,
                side_progress=side_progress,
            )
            return False, exc, event
    event = _emit_observation(state, point, round=round, side=side, attempt=attempt) if record_success else None
    return True, value, event


def _harness_identity() -> HarnessIdentity:
    """讀取 harness 的最低限度身分；不依賴 release probe 的私有介面。"""
    if os.name == "nt":
        return HarnessIdentity(platform="nt", euid=None, cap_eff=None)

    try:
        euid = os.geteuid()
        if isinstance(euid, bool) or not isinstance(euid, int) or euid < 0:
            euid = None
    except (AttributeError, OSError, TypeError, ValueError):
        euid = None

    cap_eff: int | None = None
    try:
        for line in Path("/proc/self/status").read_text(encoding="ascii").splitlines():
            if line.startswith("CapEff:"):
                raw = line.partition(":")[2].strip()
                if re.fullmatch(r"[0-9A-Fa-f]+", raw):
                    cap_eff = int(raw, 16)
                break
    except (OSError, UnicodeError, ValueError):
        cap_eff = None
    return HarnessIdentity(platform="posix", euid=euid, cap_eff=cap_eff)


def run_ab(
    manifest_path: Path,
    *,
    out_dir: Path,
    repo_root: Path,
    run: Runner = run_cmd,
    spawn: Spawner = proc.spawn,
    probe: ReleaseProbe | None = None,
    clock: Callable[[], float] = time.monotonic,
    sleep: Callable[[float], None] = time.sleep,
    now: Callable[[], str] = jsonio.utc_now_iso,
    trusted_pair_map: Mapping[str, Any] | None = None,
) -> AbRunResult:
    """依單一追加事件序列執行 Stage 3 L1.5 的 A/B。"""
    root = Path(repo_root).resolve()
    manifest = ab_manifest.load_manifest(Path(manifest_path), repo_root=root, trusted_pair_map=trusted_pair_map)
    requested = Path(out_dir)
    output = requested.resolve()
    if os.path.lexists(str(requested)):
        raise HarnessError("HARNESS_MANIFEST_INVALID", "輸出目錄已存在")
    if output == root or root in output.parents:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "輸出目錄必須位於 repo_root 之外")

    # ALLOCATED：mkdir 已成功。SECURED：以同一 inode 的 lstat 證明目錄、擁有者與權限。
    try:
        output.mkdir(mode=0o700, parents=True, exist_ok=False)
    except FileExistsError as exc:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "輸出目錄已存在") from exc
    except OSError as exc:
        raise HarnessError("HARNESS_MANIFEST_INVALID", f"無法建立輸出目錄：{type(exc).__name__}") from exc
    chmod_error: BaseException | None = None
    try:
        allocated = output.lstat()
        if os.name == "posix":
            try:
                output.chmod(0o700)
            except BaseException as exc:
                chmod_error = exc
        secured = output.lstat()
        safe = (
            stat.S_ISDIR(secured.st_mode)
            and not stat.S_ISLNK(secured.st_mode)
            and allocated.st_dev == secured.st_dev
            and allocated.st_ino == secured.st_ino
        )
        if os.name == "posix":
            safe = safe and secured.st_uid == os.geteuid() and stat.S_IMODE(secured.st_mode) == 0o700
        if not safe:
            raise OSError("security metadata mismatch")
    except BaseException as exc:
        # 未能證明 SECURED 時，絕不在目錄內寫任何內容。
        raise HarnessError("HARNESS_MANIFEST_INVALID", f"out_dir not secured: {type(exc).__name__}") from exc

    report_path = output / "ab-report.json"
    state = _RunState.create()
    if chmod_error is not None:
        _emit_exception(state, "out_dir.chmod", chmod_error,
                        general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
                        reason_use="run_only")
        state.notes.append("out_dir chmod failed; verified metadata permits report finalization")
    base_env: dict[str, str] = {}
    started_at = ""
    finished_at = ""
    tool_revision: str | None = None
    not_before: int | None = None
    identity_doc: dict[str, Any] = {"platform": None, "checked": False, "euid": None, "cap_eff": None}
    trees: dict[str, dict[str, str]] = {}
    stage3_context: dict[str, Any] | None = None
    selected_probe = probe
    orders = [("A", "B")]
    if manifest.reverify.enabled:
        orders.append(("B", "A"))

    try:
        try:
            started_at = _timestamp(now)
        except BaseException as exc:
            _emit_exception(state, "run.started_at", exc, general_reason="HARNESS_SUITE_INFRA_ERROR",
                            general_stop="block_sides", reason_use="run_only")
            started_at = jsonio.utc_now_iso()
        base_env = dict(os.environ)
        ok, value, _ = _call_dependency(
            state, "run.context_copy", _copy_candidate_context, manifest, output, state.notes,
            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
        )
        if ok:
            stage3_context = value
            if manifest.candidate_context is not None and not (output / "stage3-context.json").is_file():
                _emit_candidate(state, "run.context_copy", "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT",
                                stop="block_sides")

        if manifest.layer in {"l2", "l3"}:
            state.notes.append(f"layer {manifest.layer} runner not delivered (5B-3)")
            _emit_candidate(state, "run.layer_guard", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                            stop="block_sides")
        else:
            ok, identity, _ = _call_dependency(
                state, "run.harness_identity", _safe_harness_identity,
                general_reason="HARNESS_RELEASE_UNCONFIRMED", general_stop="block_sides",
            )
            identity_allowed = False
            if ok:
                identity_doc = _identity_report(identity)
                identity_allowed = _harness_is_allowed(identity)
                if not identity_allowed:
                    state.notes.append("harness identity is root, privileged, or unavailable")
                    _emit_candidate(state, "run.harness_identity", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED",
                                    stop="block_sides")

            if identity_allowed:
                ok, ticks, _ = _call_dependency(
                    state, "run.boot_ticks", release_check.boot_ticks_now,
                    general_reason="HARNESS_RELEASE_UNCONFIRMED", general_stop="block_sides",
                )
                if ok:
                    not_before = ticks
                else:
                    state.notes.append("boot ticks unavailable")

                if not state.journal.stop_run:
                    ok, revision, _ = _call_dependency(
                        state, "run.tool_revision", _tool_revision, run, root,
                        general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
                    )
                    if ok:
                        tool_revision = revision
                    if tool_revision is None:
                        state.notes.append("tool revision unavailable")

                if not state.journal.stop_run:
                    ok, violations, event = _call_dependency(
                        state, "run.verify_frozen", ab_manifest.verify_frozen, manifest,
                        general_reason="HARNESS_MANIFEST_DRIFT", general_stop="block_sides",
                        harness_reason=False,
                        record_success=False,
                        kwargs={"repo_root": root, "run": run, "tool_revision": tool_revision,
                                 "trusted_pair_map": trusted_pair_map},
                    )
                    if ok and violations:
                        detail = _text(violations[0])
                        _emit_candidate(state, "run.verify_frozen", "INFRA_ERROR", _classify_frozen_violation(detail),
                                        stop="block_sides")
                        state.notes.extend(_text(item) for item in violations)
                    elif ok:
                        _emit_observation(state, "run.verify_frozen")
                else:
                    ok = False
                    violations = []
                if ok and not state.journal.block_sides:
                    for side in manifest.sides:
                        ok_tree, bundle, _ = _call_dependency(
                            state, "run.bundle_tree", ab_manifest.bundle_tree_sha256, side.bundle_dir,
                            general_reason="HARNESS_MANIFEST_DRIFT", general_stop="block_sides",
                        )
                        ok_runtime, runtime, _ = _call_dependency(
                            state, "run.runtime_tree", ab_manifest.runtime_tree_sha256, side.bundle_dir,
                            general_reason="HARNESS_MANIFEST_DRIFT", general_stop="block_sides",
                        )
                        if not ok_tree or not ok_runtime:
                            break
                        trees[side.label] = {"bundle_tree_sha256": bundle, "runtime_tree_sha256": runtime}

                if not state.journal.block_sides:
                    state.notes.append("daemon_status_version not observed by bridge runner")
                    if selected_probe is None:
                        ok, selected, _ = _call_dependency(
                            state, "run.default_probe", release_check.default_probe,
                            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
                        )
                        if ok:
                            selected_probe = selected

        if not state.journal.block_sides and not state.journal.stop_run:
            for round_number, order in enumerate(orders, start=1):
                round_progress = _RoundProgress(round_number, order)
                state.rounds.append(round_progress)
                for label in order:
                    if state.journal.block_sides or state.journal.stop_run:
                        break
                    with _event_scope(round_number, label, "runner.run_side_call", 1):
                        try:
                            side_result = _run_side(
                                manifest, label, round_number, output, root, trees,
                                state=state, base_env=base_env, required_case_ids=set(manifest.case_ids),
                                run=run, spawn=spawn, probe=selected_probe, clock=clock, sleep=sleep,
                                now=now, not_before=not_before, tool_revision=tool_revision,
                                trusted_pair_map=trusted_pair_map,
                            )
                        except BaseException as exc:
                            _emit_exception(state, "runner.run_side_call", exc, round=round_number, side=label,
                                            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
                                            reason_use="round_abort")
                            progress = state.sides.get((round_number, label))
                            if progress is not None:
                                progress.abort("HARNESS_ABORTED" if isinstance(exc, KeyboardInterrupt)
                                               else "HARNESS_SUITE_INFRA_ERROR")
                            break
                    # Wrapper-style runner failure is captured at its return boundary.
                    _emit_observation(state, "runner.run_side_call", round=round_number, side=label)
                    if side_result.abort_code is not None:
                        break

                this_sides = [state.sides[(round_number, label)].result()
                              for label in order if (round_number, label) in state.sides]
                if state.journal.block_sides or state.journal.stop_run or len(this_sides) != 2:
                    local = _round_decision(state.journal.events, round_number)
                    round_progress.notes = [note for side in this_sides for note in side.notes]
                    round_progress.completed = True
                    round_progress.result = RoundResult(
                        round_number, order, None,
                        local.verdict if local else "INFRA_ERROR",
                        local.reason_code if local else "HARNESS_SUITE_INFRA_ERROR",
                        tuple(_unique([*round_progress.notes, "aborted after product failure"]
                                      if local and local.verdict == "FAIL" else round_progress.notes)),
                    )
                    # Round summaries are projections of the journal and run-owned side state.
                    state.notes.extend([])
                    continue_after_round = False
                else:
                    continue_after_round = True
                    round_result = _compare_round(
                        manifest, round_progress, this_sides, state, root, output, trusted_pair_map,
                    )
                    round_progress.result = round_result
                # Store the projection on the run object for final result/report compatibility.
                if state.journal.stop_run:
                    break
                if state.journal.block_sides:
                    break
                # A round-only comparison failure permits the planned next round.
                del continue_after_round
    except BaseException as exc:
        _emit_exception(state, "run.unhandled", exc, general_reason="HARNESS_SUITE_INFRA_ERROR",
                        general_stop="stop_run", reason_use="run_only")
        state.notes.append(f"A/B 執行器例外：{type(exc).__name__}")

    round_results = [item.result for item in state.rounds if item.result is not None]
    # Inventory is an event-bearing dependency. An exception or missing required output is run-only.
    try:
        ok, inventory, _ = _call_dependency(
            state, "run.output_inventory", _output_files, output, state.notes,
            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="none",
            kwargs={"required_paths": _required_output_paths(manifest, state.side_results(), output)},
        )
        files, inventory_error = inventory if ok else ([], True)
        if ok and inventory_error:
            _emit_candidate(state, "run.output_inventory", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
        if not ok:
            state.notes.append("附件列冊未完成：output inventory failed")
    except BaseException as exc:
        _emit_exception(state, "run.output_inventory", exc, general_reason="HARNESS_SUITE_INFRA_ERROR",
                        general_stop="none", reason_use="run_only")
        state.notes.append(f"附件列冊未完成：{type(exc).__name__}")
        files, inventory_error = [], True
    if inventory_error and not any("output file inventory" in note for note in state.notes):
        state.notes.append("output file inventory incomplete")

    try:
        finished_at = _timestamp(now)
    except BaseException as exc:
        _emit_exception(state, "run.finished_at", exc, general_reason="HARNESS_SUITE_INFRA_ERROR",
                        general_stop="none", reason_use="run_only")
        finished_at = jsonio.utc_now_iso()

    report_written = False
    report_failure: BaseException | None = None
    result: AbRunResult | None = None
    report_point = "run.report_build"
    for report_attempt in (1, 2):
        try:
            with _event_scope(None, None, "run.result_reduce", report_attempt):
                decision = _final_result(state.journal.events)
            _emit_observation(state, "run.result_reduce", attempt=report_attempt)
        except BaseException as exc:
            _emit_exception(state, "run.result_reduce", exc, attempt=report_attempt,
                            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="none",
                            reason_use="run_only")
            decision = _reduce_events(state.journal.events)
        report_kwargs = dict(
            product_failures=state.product_failures,
            baseline_failures=state.baseline_failures,
            unverified_failures=state.unverified_failures,
            safety_violations=state.safety_violations,
            safety_findings=state.safety_findings,
            files=files,
            verdict=decision.verdict,
            reason_code=decision.reason_code,
            started_at=started_at,
            finished_at=finished_at,
            tool_revision=tool_revision,
            not_before=not_before,
            harness_identity=identity_doc,
            notes=state.notes,
        )
        try:
            with _event_scope(None, None, "run.report_build", report_attempt):
                report = _build_report(
                    manifest, trees, stage3_context, state.side_results(), round_results,
                    events=state.journal.public_events(), decision=_decision_report(decision), **report_kwargs,
                )
            _emit_observation(state, "run.report_build", attempt=report_attempt)
            report["events"] = state.journal.public_events()
            report["decision"] = _decision_report(decision)
            report_point = "run.report_dumps"
            with _event_scope(None, None, "run.report_dumps", report_attempt):
                serialized = jsonio.dumps_report(report)
            _emit_observation(state, "run.report_dumps", attempt=report_attempt)
            # Include the build/dump return records in the serialized document.
            report["events"] = state.journal.public_events()
            result = AbRunResult(
                decision.verdict, decision.reason_code, manifest.source_sha256,
                tuple(state.side_results()), tuple(round_results), report_path,
            )
            report_point = "run.report_atomic_write"
            with _event_scope(None, None, "run.report_atomic_write", report_attempt):
                jsonio.atomic_write_text(report_path, jsonio.dumps_report(report))
            report_written = True
            break
        except BaseException as exc:
            report_failure = exc
            _emit_exception(
                state, report_point, exc, attempt=report_attempt, general_reason="HARNESS_SUITE_INFRA_ERROR",
                general_stop="none", reason_use="run_only",
            )
            state.notes.append(f"報告收尾第 {report_attempt} 次失敗：{type(exc).__name__}: {exc}")
            if report_attempt == 1:
                continue
            break

    if not report_written:
        if state.journal.first_non_general is not None:
            raise state.journal.first_non_general
        if report_failure is not None:
            raise RuntimeError(
                f"ab-report.json 收尾失敗：{type(report_failure).__name__}: {report_failure}；"
                + "; ".join(state.notes)
            ) from report_failure
    if state.journal.first_non_general is not None:
        raise state.journal.first_non_general
    assert result is not None
    return result


def _decision_report(decision: _Decision) -> dict[str, Any]:
    return {"verdict": decision.verdict, "reason_code": decision.reason_code,
            "winner_seq": decision.winner_seq, "reason_seq": decision.reason_seq}


def _final_result(events: list[dict[str, Any]]) -> _Decision:
    """以完整事件序列計算決策。"""
    return _reduce_events(events)


def _reduce_events(events: list[dict[str, Any]]) -> _Decision:
    candidates = [event for event in events if event.get("verdict") in VERDICT_PRECEDENCE]
    if not candidates:
        # An explicit synthetic candidate prevents an empty event journal from looking like PASS.
        raise ValueError("event journal has no decision candidates")
    ranks = {verdict: index for index, verdict in enumerate(VERDICT_PRECEDENCE)}
    winner = min(candidates, key=lambda event: (ranks[event["verdict"]], event["seq"]))
    verdict = winner["verdict"]
    reason_code = winner.get("reason_code")
    reason_seq = winner["seq"]
    if verdict == "FAIL":
        same_round = [event for event in events if event.get("round") == winner.get("round")]
        aborts = [event for event in same_round if event.get("_reason_use") == "round_abort"]
        comparators = [event for event in same_round if event.get("_reason_use") == "round_comparator"]
        combines = [event for event in same_round if event.get("_reason_use") == "round_combine"
                    and event.get("verdict") == "FAIL"]
        if aborts:
            chosen = min(aborts, key=lambda event: event["seq"])
            reason_code, reason_seq = chosen.get("reason_code"), chosen["seq"]
        elif comparators:
            chosen = min(comparators, key=lambda event: event["seq"])
            reason_code, reason_seq = "HARNESS_COMPARATOR_ERROR", chosen["seq"]
        elif combines:
            chosen = min(combines, key=lambda event: event["seq"])
            reason_code, reason_seq = chosen.get("reason_code"), chosen["seq"]
        else:
            reason_code, reason_seq = None, winner["seq"]
    return _Decision(verdict, reason_code, winner["seq"], reason_seq)


def _round_decision(events: list[dict[str, Any]], round_number: int) -> _Decision | None:
    candidates = [event for event in events if event.get("round") == round_number
                  and event.get("verdict") in VERDICT_PRECEDENCE]
    if not candidates:
        return None
    return _reduce_events(candidates)


def _compare_round(
    manifest: AbManifest,
    progress: _RoundProgress,
    sides: list[SideResult],
    state: _RunState,
    root: Path,
    out_dir: Path,
    trusted_pair_map: Mapping[str, Any] | None,
) -> RoundResult:
    round_number = progress.round
    order = progress.order

    def call(point: str, phase: str, function: Callable[..., Any], *args: Any, **kwargs: Any):
        outcome = _call_dependency(
            state, point, function, *args, round=round_number, attempt=1,
            general_reason="HARNESS_COMPARATOR_ERROR", general_stop="round_only",
            reason_use="round_comparator", kwargs=kwargs,
        )
        if not outcome[0]:
            exc = outcome[1]
            progress.notes.append(f"comparator failed: {type(exc).__name__}: {exc}")
        return outcome

    ok, required, _ = call("round.required_cases", "required_cases", ab_manifest.required_cases,
                           manifest, repo_root=root)
    if not ok:
        return _round_error_result(progress, state, None)
    required_case_ids, _cases = required
    changes_path = _input_path(root, manifest.allowed_differences.path)
    ok, registered, _ = call("round.load_registered", "load_registered", ab_verdict.load_registered_changes,
                             changes_path)
    if not ok:
        return _round_error_result(progress, state, None)
    ok, case_change_map, _ = call("round.case_changes", "case_changes", ab_verdict.case_changes,
                                  changes_path)
    if not ok:
        return _round_error_result(progress, state, None)
    a_side = next(side for side in sides if side.label == "A")
    b_side = next(side for side in sides if side.label == "B")
    ok, diff, _ = call("round.diff_l15", "diff_l15", ab_diff.diff_l15,
                       a_side.report_dir, b_side.report_dir,
                       registered=registered, case_changes=case_change_map,
                       required_case_ids=required_case_ids,
                       rules_path=root / "contracts" / "ab_normalization.yaml")
    if not ok:
        return _round_error_result(progress, state, None)
    progress.diff = diff
    # Product failures returned by T7 are diagnostics; the combine event is the decision source.
    def collect_product_failures() -> list[dict[str, Any]]:
        rows = ab_verdict.collect_product_failures(manifest.layer, diff=diff, registered=registered)
        for row in rows:
            side = row.get("side")
            if side in {"a", "b"}:
                _append_finding(state.product_failures, {
                    **row, "round": round_number,
                    "report_ref": f"r{round_number}-{side.upper()}/report",
                })
        return rows

    ok, _rows, _ = call("round.collect_product_failures", "collect_product_failures",
                        collect_product_failures)
    if not ok:
        return _round_error_result(progress, state, diff)
    ok, combined, _ = call("round.combine", "combine", ab_verdict.combine, manifest.layer,
                           a_status=_suite_status(a_side.suite), b_status=_suite_status(b_side.suite),
                           diff=diff, registered=registered)
    if not ok:
        return _round_error_result(progress, state, diff)
    verdict, reason, notes = combined
    _emit_candidate(state, "round.combine", verdict, reason, round=round_number,
                            stop="none", reason_use="round_combine", kind="decision")
    progress.completed = True
    combined_notes = _unique([*notes, *(note for side in sides for note in side.notes)])
    return RoundResult(round_number, order, diff, verdict, reason, tuple(combined_notes))


def _round_error_result(progress: _RoundProgress, state: _RunState, diff: dict | None) -> RoundResult:
    decision = _round_decision(state.journal.events, progress.round)
    verdict = "INFRA_ERROR" if decision is None else decision.verdict
    reason = "HARNESS_COMPARATOR_ERROR" if decision is None else decision.reason_code
    progress.completed = True
    return RoundResult(progress.round, progress.order, diff, verdict, reason, tuple(progress.notes or ()))


def _run_side(
    manifest: AbManifest,
    label: str,
    round_number: int,
    out_dir: Path,
    repo_root: Path,
    trees: Mapping[str, Mapping[str, str]],
    *,
    state: _RunState,
    base_env: Mapping[str, str],
    required_case_ids: set[str],
    run: Runner,
    spawn: Spawner,
    probe: ReleaseProbe,
    clock: Callable[[], float],
    sleep: Callable[[float], None],
    now: Callable[[], str],
    not_before: int | None,
    tool_revision: str | None,
    trusted_pair_map: Mapping[str, Any] | None,
) -> SideResult:
    side = _side(manifest, label)
    progress = _SideProgress(label, side.role, round_number, out_dir / f"r{round_number}-{label}" / "report")
    state.add_side(progress)

    def dependency(
        point: str, phase: str, function: Callable[..., Any], *args: Any,
        reason: str = "HARNESS_SUITE_INFRA_ERROR", stop: str = "block_sides",
        harness_reason: bool = False, kwargs: Mapping[str, Any] | None = None,
    ) -> tuple[bool, Any]:
        ok, value, event = _call_dependency(
            state, point, function, *args, round=round_number, side=label,
            general_reason=reason, general_stop=stop,
            reason_use="round_abort" if stop in {"block_sides", "stop_run"} else "run_only",
            harness_reason=harness_reason, side_progress=progress, kwargs=kwargs,
        )
        if not ok:
            exc = value
            if point in {
                "side.release_match_paths", "side.snapshot", "side.verify_released", "side.cleanup",
                "side.post_bundle_tree", "side.post_runtime_tree",
            }:
                progress.release_cause_seq = event["seq"] if event is not None else None
                if isinstance(exc, HarnessError):
                    progress.release_error = exc.detail or str(exc)
                else:
                    progress.release_error = f"{point} failed: {type(exc).__name__}: {exc}"
            code = (exc.code if harness_reason and isinstance(exc, HarnessError) else
                    "HARNESS_ABORTED" if isinstance(exc, KeyboardInterrupt) else
                    "HARNESS_SUITE_INFRA_ERROR" if not isinstance(exc, Exception) else reason)
            progress.abort(code, f"{point} raised {type(exc).__name__}")
        return ok, value

    ok, started = dependency("side.started_at", "started_at", _timestamp, now,
                             reason="HARNESS_SUITE_INFRA_ERROR")
    if ok:
        progress.started_at = started
    else:
        progress.started_at = jsonio.utc_now_iso()

    ok, violations = dependency(
        "side.verify_frozen", "verify_frozen", ab_manifest.verify_frozen, manifest,
        reason="HARNESS_MANIFEST_DRIFT", kwargs={"repo_root": repo_root, "run": run,
        "tool_revision": tool_revision, "trusted_pair_map": trusted_pair_map},
    )
    if ok and violations:
        reason = "HARNESS_MANIFEST_DRIFT"
        _emit_candidate(state, "side.verify_frozen", "INFRA_ERROR", reason, round=round_number,
                        side=label, stop="block_sides", reason_use="round_abort", side_progress=progress)
        progress.abort(reason, "; ".join(_text(item) for item in violations))

    if not progress.abort_code:
        ok, bundle = dependency("side.pre_bundle_tree", "pre_bundle_tree",
                                ab_manifest.bundle_tree_sha256, side.bundle_dir,
                                reason="HARNESS_MANIFEST_DRIFT")
        ok2, runtime = dependency("side.pre_runtime_tree", "pre_runtime_tree",
                                  ab_manifest.runtime_tree_sha256, side.bundle_dir,
                                  reason="HARNESS_MANIFEST_DRIFT")
        if ok and ok2 and {"bundle_tree_sha256": bundle, "runtime_tree_sha256": runtime} != trees.get(label):
            _emit_candidate(state, "side.pre_bundle_tree", "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT",
                            round=round_number, side=label, stop="block_sides",
                            reason_use="round_abort", side_progress=progress)
            progress.abort("HARNESS_MANIFEST_DRIFT", "bundle tree changed before side")

    if not progress.abort_code:
        ok, instance = dependency(
            "side.fresh_instance", "fresh_instance", dut_state.fresh_instance,
            manifest, side, reason="HARNESS_DUT_NOT_CLEAN", harness_reason=True,
            kwargs={"round": round_number, "base_dir": out_dir, "base_env": base_env},
        )
        if ok:
            progress.instance = instance
            progress.report_dir = instance.report_dir
    instance = progress.instance

    if instance is not None and not progress.abort_code:
        ok, violations = dependency(
            "side.verify_clean", "verify_clean", dut_state.verify_clean,
            manifest, instance, side, reason="HARNESS_DUT_NOT_CLEAN",
            harness_reason=True, kwargs={"run": run, "clock": clock, "sleep": sleep},
        )
        if ok:
            progress.clean_violations = list(violations)
            if violations:
                _emit_candidate(state, "side.verify_clean", "INFRA_ERROR", "HARNESS_DUT_NOT_CLEAN",
                                round=round_number, side=label, stop="block_sides",
                                reason_use="round_abort", side_progress=progress)
                progress.abort("HARNESS_DUT_NOT_CLEAN", "; ".join(violations))

    if instance is not None and not progress.abort_code:
        progress.suite_entered = True
        ok, suite_run = dependency(
            "side.suite", "suite", suites.run_side, manifest, side, instance,
            reason="HARNESS_SUITE_INFRA_ERROR", harness_reason=True,
            kwargs={"run": run, "spawn": spawn, "now": now,
            "probe": probe, "not_before": not_before, "clock": clock},
        )
        if ok:
            progress.suite = suite_run
            progress.notes.extend(suite_run.notes)
            if suite_run.status == "INFRA_ERROR":
                code = _suite_error_code(suite_run)
                _emit_candidate(state, "side.suite_status", "INFRA_ERROR", code,
                                round=round_number, side=label, stop="block_sides",
                                reason_use="round_abort", side_progress=progress)
                progress.abort(code, "; ".join(suite_run.notes))
            elif suite_run.status not in {"PASS", "FAIL"}:
                _emit_candidate(state, "side.suite_status", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                                round=round_number, side=label, stop="block_sides",
                                reason_use="round_abort", side_progress=progress)
                progress.abort("HARNESS_SUITE_INFRA_ERROR", f"unsupported suite status: {suite_run.status!r}")
            else:
                _emit_observation(state, "side.suite_status", round=round_number, side=label)
            ok, identity_violations = dependency(
                "side.verify_identity", "verify_identity", suites.verify_run_identity,
                manifest, side, suite_run, reason="HARNESS_ARTIFACT_MISMATCH",
                kwargs={"expected_trees": trees[label]},
            )
            if ok:
                progress.identity_violations = list(identity_violations)
                progress.identity_verified = not identity_violations
                if identity_violations:
                    _emit_candidate(state, "side.verify_identity", "INFRA_ERROR", "HARNESS_ARTIFACT_MISMATCH",
                                    round=round_number, side=label, stop="block_sides",
                                    reason_use="round_abort", side_progress=progress)
                    progress.abort("HARNESS_ARTIFACT_MISMATCH", "; ".join(identity_violations))
    if progress.suite_entered:
        # suite 未回傳時，仍只讀實際已落盤來源；身分尚未核實，來源只能進 unverified。
        _collect_findings(state, progress, required_case_ids, out_dir)

    if instance is not None:
        # Release snapshot, verification and cleanup always run, including after a stop latch.
        try:
            match_paths_ok, match_paths = dependency(
                "side.release_match_paths", "release_match_paths", suites.release_match_paths,
                manifest, side, reason="HARNESS_RELEASE_UNCONFIRMED",
            )
            if match_paths_ok:
                ok, snapshot = dependency(
                    "side.snapshot", "snapshot", release_check.snapshot_from_endpoints,
                    instance.report_dir / suites.REPORT_ENDPOINTS, manifest.release,
                    reason="HARNESS_RELEASE_UNCONFIRMED",
                    kwargs={"match_paths": tuple(os.path.realpath(value) for value in match_paths),
                    "clock": clock, "not_before": not_before},
                )
                if ok:
                    progress.pre_stop = snapshot
            elif progress.release_error is None:
                progress.release_error = "release match paths unavailable"

            if progress.pre_stop is not None:
                ok, release_result = dependency(
                    "side.verify_released", "verify_released", release_check.verify_released,
                    progress.pre_stop, manifest.release, reason="HARNESS_RELEASE_UNCONFIRMED",
                    kwargs={"probe": probe, "clock": clock, "sleep": sleep},
                )
                if ok:
                    progress.release = release_result
            if progress.release is None or not progress.release.released:
                if progress.release_error is None and progress.release is None:
                    progress.release_error = "release snapshot or verification unavailable"
                progress.release = progress.release or _failed_release()
                _emit_candidate(state, "side.release_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED",
                                round=round_number, side=label, stop="block_sides",
                                reason_use="round_abort", side_progress=progress,
                                cause_seq=progress.release_cause_seq, kind="derived")
                progress.abort("HARNESS_RELEASE_UNCONFIRMED", "release unconfirmed")
            else:
                _emit_observation(state, "side.release_result", round=round_number, side=label)
        except BaseException as exc:
            # The dependency already emits the exception event. Synthesize the required failed release result.
            progress.release_error = f"release check failed: {type(exc).__name__}"
            progress.release = _failed_release()
            if progress.abort_code is None:
                progress.abort("HARNESS_RELEASE_UNCONFIRMED", progress.release_error)

        ok, cleanup = dependency("side.cleanup", "cleanup", dut_state.cleanup_instance, instance,
                                 reason="HARNESS_RELEASE_UNCONFIRMED")
        if ok:
            progress.cleanup_violations = list(cleanup)
            if cleanup:
                progress.abort("HARNESS_RELEASE_UNCONFIRMED", "; ".join(cleanup))
                _emit_candidate(state, "side.cleanup_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED",
                                round=round_number, side=label, stop="block_sides",
                                reason_use="round_abort", cause_seq=progress.release_cause_seq,
                                side_progress=progress, kind="derived")
        else:
            exc = cleanup
            progress.cleanup_violations = [f"instance cleanup interrupted: {type(exc).__name__}"]
            _emit_candidate(state, "side.cleanup_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED",
                            round=round_number, side=label, stop="block_sides",
                            reason_use="round_abort", cause_seq=progress.release_cause_seq,
                            side_progress=progress, kind="derived")
        for point, function in (("side.post_bundle_tree", ab_manifest.bundle_tree_sha256),
                                ("side.post_runtime_tree", ab_manifest.runtime_tree_sha256)):
            ok, current = dependency(point, point, function, side.bundle_dir,
                                     reason="HARNESS_MANIFEST_DRIFT")
            if ok:
                key = "bundle_tree_sha256" if point.endswith("bundle_tree") else "runtime_tree_sha256"
                if current != trees.get(label, {}).get(key):
                    _emit_candidate(state, point, "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT",
                                    round=round_number, side=label, stop="block_sides",
                                    reason_use="round_abort", side_progress=progress)
                    progress.abort("HARNESS_MANIFEST_DRIFT", "bundle tree changed during side")
            elif not isinstance(current, Exception):
                _emit_candidate(state, f"{point}_unverified", "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT",
                                round=round_number, side=label, stop="block_sides",
                                reason_use="round_abort", cause_seq=progress.release_cause_seq,
                                kind="derived", side_progress=progress)

    ok, finished = dependency("side.finished_at", "finished_at", _timestamp, now,
                              reason="HARNESS_SUITE_INFRA_ERROR", stop="none")
    progress.finished_at = finished if ok else progress.started_at
    return progress.result()


def _collect_findings(state: _RunState, progress: _SideProgress, required_case_ids: set[str], out_dir: Path) -> None:
    report_ref = progress.report_dir.relative_to(out_dir).as_posix()
    found = None
    for attempt in (1, 2):
        with _event_scope(progress.round, progress.label, "side.collect_findings", attempt):
            try:
                found = ab_diff.collect_side_findings(
                    progress.report_dir, side=progress.label.lower(), required_case_ids=required_case_ids,
                    round=progress.round, report_ref=report_ref,
                )
            except BaseException as exc:
                non_general = not isinstance(exc, Exception)
                reason = ("HARNESS_ABORTED" if isinstance(exc, KeyboardInterrupt) else
                          "HARNESS_SUITE_INFRA_ERROR" if non_general else "HARNESS_COMPARATOR_ERROR")
                stop = "stop_run" if non_general else "none"
                _emit_exception(state, "side.collect_findings", exc, round=progress.round,
                                side=progress.label, attempt=attempt,
                                general_reason="HARNESS_COMPARATOR_ERROR", general_stop="none",
                                reason_use="round_abort" if non_general else "run_only")
                if non_general:
                    progress.abort(reason, "side findings collection interrupted")
                continue
            _emit_observation(state, "side.collect_findings", round=progress.round,
                              side=progress.label, attempt=attempt)
            break
    if found is None:
        progress.notes.append(f"{progress.label} side findings unavailable after two attempts")
        return
    if not progress.identity_verified:
        why = "suite artifact identity was not verified"
        for row in [*found["failures"], *found["unverified_failures"]]:
            _append_finding(state.unverified_failures, {**row, "unverified_reason": why})
        return
    target = state.product_failures if progress.label == "B" else state.baseline_failures
    for row in found["failures"]:
        _append_finding(target, row)
        if progress.label == "B":
            _emit_candidate(state, "side.collect_findings", "FAIL", None, round=progress.round,
                            side=progress.label, stop="none", reason_use="finding", kind="finding")
    for row in found["unverified_failures"]:
        _append_finding(state.unverified_failures, row)
    for token in found["safety_violations"]:
        if token not in state.safety_violations:
            state.safety_violations.append(token)
        record = {"token": token, "round": progress.round, "report_ref": report_ref}
        if record not in state.safety_findings:
            state.safety_findings.append(record)
            _emit_candidate(state, "side.collect_findings", "FAIL", None, round=progress.round,
                            side=progress.label, stop="none", reason_use="finding", kind="finding")
    progress.findings_collected = True


def _suite_error_code(suite_run: SuiteRun) -> str:
    for note in suite_run.notes:
        for code in ("HARNESS_FAILURE_RETENTION_UNVERIFIED", "HARNESS_OD09_NOT_FROZEN"):
            if note.startswith(code):
                return code
    return "HARNESS_SUITE_INFRA_ERROR"


def _round_result_from_events(events: list[dict[str, Any]], round_number: int, order: tuple[str, str]) -> RoundResult:
    decision = _round_decision(events, round_number)
    if decision is None:
        return RoundResult(round_number, order, None, "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR", ())
    return RoundResult(round_number, order, None, decision.verdict, decision.reason_code, ())


def _collect_diff_product_failures(
    layer: str,
    diff: Any,
    registered: Mapping[str, str],
    round_number: int,
    product_failures: list[dict[str, Any]],
) -> None:
    """合併 T7 由已核實差異判出的產品 FAIL，並補上輪次與原始側報告位置。"""
    if not isinstance(diff, dict):
        return
    for row in ab_verdict.collect_product_failures(layer, diff=diff, registered=registered):
        side = row.get("side")
        if side not in {"a", "b"}:
            continue
        _append_finding(product_failures, {
            **row,
            "round": round_number,
            "report_ref": f"r{round_number}-{side.upper()}/report",
        })


def _has_product_failure(
    product_failures: list[dict[str, Any]],
    baseline_failures: list[dict[str, Any]],
    safety_findings: list[dict[str, Any]],
    round_number: int,
) -> bool:
    del baseline_failures  # baseline FAIL 是 BASELINE_INVALID，不是候選產品 FAIL。
    return (any(row.get("round") == round_number for row in product_failures)
            or any(row.get("round") == round_number for row in safety_findings))


def _append_finding(target: list[dict[str, Any]], row: Mapping[str, Any]) -> None:
    key = (row.get("side"), row.get("case"), row.get("source_ref"), row.get("round"))
    if not any(
        (item.get("side"), item.get("case"), item.get("source_ref"), item.get("round")) == key
        for item in target
    ):
        target.append(dict(row))


def _build_report(
    manifest: AbManifest,
    trees: Mapping[str, Mapping[str, str]],
    stage3_context: dict[str, Any] | None,
    side_results: list[SideResult],
    rounds: list[RoundResult],
    *,
    product_failures: list[dict[str, Any]],
    baseline_failures: list[dict[str, Any]],
    unverified_failures: list[dict[str, Any]],
    safety_violations: list[str],
    safety_findings: list[dict[str, Any]],
    files: list[dict[str, str]],
    verdict: str,
    reason_code: str | None,
    started_at: str,
    finished_at: str,
    tool_revision: str | None,
    not_before: int | None,
    harness_identity: Mapping[str, Any],
    notes: list[str],
    events: list[dict[str, Any]],
    decision: Mapping[str, Any],
) -> dict[str, Any]:
    tool_rows: list[dict[str, Any]] = []
    for frozen in manifest.tools:
        item: dict[str, Any] = {"path": frozen.path}
        if isinstance(frozen, ab_manifest.FrozenTree):
            item["tree_sha256"] = frozen.tree_sha256
        else:
            item["sha256"] = frozen.sha256
        tool_rows.append(item)
    stage3_tree = next(
        (item.tree_sha256 for item in manifest.tools
         if isinstance(item, ab_manifest.FrozenTree) and item.path == "tools/stage3"),
        None,
    )
    host_name = socket.gethostname()
    report_notes = list(notes)
    return {
        "schema_version": 2,
        "events": events,
        "decision": dict(decision),
        "ab_manifest_sha256": manifest.source_sha256,
        "run_id": manifest.run_id,
        "layer": manifest.layer,
        "platform": manifest.platform,
        "stage": manifest.stage,
        "contract_revision": manifest.contract_revision,
        "case_list_sha256": manifest.case_list.sha256,
        "case_lock_sha256": manifest.case_lock.sha256,
        "required_cases_sha256": manifest.required_cases_sha256,
        "required_case_set": manifest.required_case_set,
        "case_ids": list(manifest.case_ids),
        "stage3_context": stage3_context,
        "files": files,
        "tools": tool_rows,
        "tool_revision": tool_revision,
        "tools_stage3_tree_sha256": stage3_tree,
        "dut": {
            "kind": manifest.dut.kind,
            "transport": manifest.dut.transport,
            "com_pair": _jsonable(manifest.dut.com_pair),
            "image": manifest.dut.image,
            "image_digest": manifest.dut.image_digest,
            "boards": list(manifest.dut.boards),
        },
        "authorization": _authorization_report(manifest),
        "endpoint": manifest.endpoint,
        "host": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "hostname_sha256_16": hashlib.sha256(host_name.encode("utf-8")).hexdigest()[:16],
        },
        "harness_identity": dict(harness_identity),
        "not_before": not_before,
        "sides": [_side_report(manifest, side, trees.get(side.label, {})) for side in side_results],
        "rounds": [_round_report(item) for item in rounds],
        "product_failures": product_failures,
        "baseline_failures": baseline_failures,
        "unverified_failures": unverified_failures,
        "safety_violations": safety_violations,
        "safety_findings": safety_findings,
        "verdict": verdict,
        "reason_code": reason_code,
        "started_at": started_at,
        "finished_at": finished_at,
        "notes": report_notes,
    }


def _side_report(manifest: AbManifest, result: SideResult, trees: Mapping[str, str]) -> dict[str, Any]:
    side = _side(manifest, result.label)
    suite_doc = None
    daemon_status_version = None
    if result.suite is not None:
        suite_doc = {
            "status": result.suite.status,
            "rc": result.suite.rc,
            "identity": _jsonable(result.suite.identity),
        }
    release_doc = _release_report(result.release)
    if release_doc is not None and result.release_error is not None:
        release_doc["error"] = result.release_error
    return {
        "label": result.label,
        "role": result.role,
        "round": result.round,
        "status": (result.suite.status if result.suite is not None
                   else "aborted" if result.abort_code is not None else "not_run"),
        "release_manifest_sha256": side.release_manifest.sha256,
        "runtime_digest": ab_manifest.runtime_digest(side.manifest_doc),
        "bundle_tree_sha256": trees.get("bundle_tree_sha256"),
        "runtime_tree_sha256": trees.get("runtime_tree_sha256"),
        "cli_exe": os.path.realpath(str(side.cli_exe)),
        "cli_sha256": _file_digest(side.cli_exe),
        "daemon_exe": os.path.realpath(str(side.daemon_exe)),
        "daemon_sha256": _file_digest(side.daemon_exe),
        "bundle_version": side.manifest_doc.get("bundle_version"),
        "daemon_status_version": daemon_status_version,
        "suite": suite_doc,
        "identity_violations": list(result.identity_violations),
        "identity_verified": result.identity_verified,
        "instance_fresh_violations": list(result.clean_violations),
        "pre_stop": _pre_stop_report(result.pre_stop),
        "release": release_doc,
        "cleanup_violations": list(result.cleanup_violations),
        "notes": list(result.notes),
        "started_at": result.started_at,
        "finished_at": result.finished_at,
        "abort_code": result.abort_code,
    }


def _release_report(result: ReleaseResult | None) -> dict[str, Any] | None:
    if result is None:
        return None
    return {
        "released": result.released,
        "checks": [asdict(item) for item in result.checks],
        "elapsed_s": result.elapsed_s,
    }


def _pre_stop_report(snapshot: PreStopSnapshot | None) -> dict[str, Any] | None:
    if snapshot is None:
        return None
    return {
        "daemon_pid": snapshot.daemon_pid,
        "descendant_pids": list(snapshot.descendant_pids),
        "match_paths": list(snapshot.match_paths),
        "endpoints": list(snapshot.endpoints),
        "device_paths": list(snapshot.device_paths),
        "lock_paths": list(snapshot.lock_paths),
        "captured_at": snapshot.captured_at,
        "evidence_gaps": list(snapshot.evidence_gaps),
        "not_before": snapshot.not_before,
    }


def _round_report(result: RoundResult) -> dict[str, Any]:
    return {
        "round": result.round,
        "order": list(result.order),
        "diff": _jsonable(result.diff),
        "verdict": result.verdict,
        "reason_code": result.reason_code,
        "notes": list(result.notes),
    }


def _authorization_report(manifest: AbManifest) -> dict[str, Any] | None:
    authorization = manifest.authorization
    if authorization is None:
        return None
    return {
        "allow_destructive": authorization.allow_destructive,
        "decision_ref": authorization.decision_ref,
        "boards": list(authorization.boards),
    }


def _required_output_paths(manifest: AbManifest, sides: list[SideResult], out_dir: Path) -> list[Path]:
    """列出 PASS 報告必須保全的 context 複本與已建立側別端點快照。"""
    required: list[Path] = []
    if manifest.candidate_context is not None:
        required.append(out_dir / "stage3-context.json")
    for side in sides:
        if side.suite is not None or side.pre_stop is not None or side.report_dir.is_dir():
            required.append(side.report_dir / suites.REPORT_ENDPOINTS)
    return required


def _output_files(
    out_dir: Path,
    notes: list[str],
    *,
    required_paths: list[Path],
) -> tuple[list[dict[str, str]], bool]:
    files: list[dict[str, str]] = []
    inventory_error = False
    required: set[str] = set()
    for path in required_paths:
        try:
            relative = Path(path).relative_to(out_dir).as_posix()
            if not relative or relative == "." or relative.startswith("../"):
                raise ValueError("required output path is not a file beneath out_dir")
            required.add(relative)
        except (TypeError, ValueError):
            inventory_error = True
            notes.append("required output file is outside out_dir or has an invalid path")

    def onerror(exc: OSError) -> None:
        nonlocal inventory_error
        inventory_error = True
        notes.append(f"output file inventory incomplete: {type(exc).__name__}")

    try:
        for current, dirnames, filenames in os.walk(out_dir, topdown=True, followlinks=False, onerror=onerror):
            current_path = Path(current)
            safe_dirs: list[str] = []
            for dirname in dirnames:
                path = current_path / dirname
                try:
                    if stat.S_ISDIR(path.lstat().st_mode):
                        safe_dirs.append(dirname)
                    else:
                        inventory_error = True
                        notes.append(f"output symlink or non-directory omitted: {path.relative_to(out_dir).as_posix()}")
                except OSError:
                    inventory_error = True
                    notes.append(f"output directory unavailable: {path.relative_to(out_dir).as_posix()}")
            dirnames[:] = safe_dirs
            for filename in filenames:
                path = current_path / filename
                if path == out_dir / "ab-report.json":
                    # 本次執行器報告是列冊輸出本身，不屬於原始 suite 證據。
                    continue
                try:
                    metadata = path.lstat()
                    if not stat.S_ISREG(metadata.st_mode):
                        inventory_error = True
                        notes.append(f"output symlink or non-regular file omitted: {path.relative_to(out_dir).as_posix()}")
                        continue
                    resolved = path.resolve(strict=True)
                    resolved.relative_to(out_dir)
                    digest = jsonio.sha256_file(path)
                    if not isinstance(digest, str) or re.fullmatch(r"[0-9a-f]{64}", digest) is None:
                        raise ValueError("invalid SHA-256 result")
                except Exception:  # noqa: BLE001 - 附件雜湊與路徑檢查皆 fail closed
                    inventory_error = True
                    notes.append(f"output file could not be inventoried: {path.relative_to(out_dir).as_posix()}")
                    continue
                files.append({"path": path.relative_to(out_dir).as_posix(), "sha256": digest})
    except Exception as exc:  # noqa: BLE001 - 列冊遍歷不完整不得判 PASS
        inventory_error = True
        notes.append(f"output file inventory incomplete: {type(exc).__name__}")

    listed = {item["path"] for item in files}
    for relative in sorted(required - listed):
        inventory_error = True
        notes.append(f"required output file unavailable: {relative}")
    return sorted(files, key=lambda item: item["path"]), inventory_error


def _copy_candidate_context(
    manifest: AbManifest,
    out_dir: Path,
    notes: list[str],
) -> dict[str, Any] | None:
    frozen = manifest.candidate_context
    document = manifest.candidate_context_doc
    if frozen is None or not isinstance(document, Mapping):
        return None
    source = Path(frozen.path)
    if not source.is_absolute():
        source = manifest.repo_root / source
    target = out_dir / "stage3-context.json"
    try:
        data = source.read_bytes()
        digest = hashlib.sha256(data).hexdigest()
        if digest != frozen.sha256:
            notes.append("candidate context changed after manifest load")
            return {"sha256": frozen.sha256, "context": _jsonable(document)}
        with target.open("xb") as stream:
            stream.write(data)
        return {"sha256": frozen.sha256, "context": _jsonable(document)}
    except (OSError, RuntimeError, ValueError) as exc:
        notes.append(f"candidate context copy failed: {type(exc).__name__}")
        return {"sha256": frozen.sha256, "context": _jsonable(document)}


def _tool_revision(run: Runner, repo_root: Path) -> str | None:
    try:
        result = run(["git", "-C", str(repo_root), "rev-parse", "--verify", "HEAD"], timeout=15)
    except Exception:
        return None
    value = _text(getattr(result, "stdout", "")).strip()
    if (getattr(result, "rc", -1) != 0 or getattr(result, "timed_out", False)
            or re.fullmatch(r"[0-9a-f]{40}", value) is None):
        return None
    return value


def _harness_is_allowed(identity: HarnessIdentity) -> bool:
    if not isinstance(identity, HarnessIdentity):
        return False
    if identity.platform == "nt":
        return True
    if identity.platform != "posix":
        return False
    if (isinstance(identity.euid, bool) or not isinstance(identity.euid, int) or identity.euid < 0
            or isinstance(identity.cap_eff, bool) or not isinstance(identity.cap_eff, int) or identity.cap_eff < 0):
        return False
    return identity.euid != 0 and not (identity.cap_eff & _CAP_SYS_ADMIN)


def _safe_harness_identity() -> HarnessIdentity:
    try:
        identity = _harness_identity()
    except Exception:
        return HarnessIdentity(platform="posix", euid=None, cap_eff=None)
    if not isinstance(identity, HarnessIdentity):
        return HarnessIdentity(platform="posix", euid=None, cap_eff=None)
    return identity


def _identity_report(identity: HarnessIdentity) -> dict[str, Any]:
    return {
        "platform": identity.platform,
        "checked": identity.platform == "posix",
        "euid": identity.euid,
        "cap_eff": identity.cap_eff,
    }


def _classify_frozen_violation(violation: str) -> str:
    if violation.startswith(_CASE_SET_PREFIXES):
        return "HARNESS_CASE_SET_INCOMPLETE"
    if violation.startswith(_AUTHORIZATION_PREFIXES):
        return "HARNESS_AUTHORIZATION_MISSING"
    return "HARNESS_MANIFEST_DRIFT"


def _suite_status(suite_run: SuiteRun | None) -> str:
    return suite_run.status if suite_run is not None else "INFRA_ERROR"


def _side(manifest: AbManifest, label: str) -> AbSide:
    return manifest.sides[0] if label == "A" else manifest.sides[1]


def _input_path(repo_root: Path, value: str) -> Path:
    path = Path(value)
    return path if path.is_absolute() else repo_root / path


def _unknown_release(detail: str) -> ReleaseResult:
    check = release_check.CheckOutcome("leaked_daemon", "", "unknown", detail)
    return ReleaseResult(False, (check,), 0.0)


def _failed_release() -> ReleaseResult:
    return ReleaseResult(False, (), 0.0)


def _file_digest(path: Path) -> str | None:
    try:
        return jsonio.sha256_file(path)
    except OSError:
        return None


def _timestamp(now: Callable[[], str]) -> str:
    try:
        value = now()
        if isinstance(value, str) and value:
            return value
    except Exception:
        pass
    return jsonio.utc_now_iso()


def _text(value: Any) -> str:
    if isinstance(value, bytes):
        return value.decode("utf-8", errors="replace")
    return str(value)


def _append_exception_detail(exc: BaseException, detail: str) -> None:
    """可用時以 note 附加診斷，不修改原始例外的型別與參數。"""
    try:
        add_note = getattr(exc, "add_note", None)
        if callable(add_note):
            add_note(detail)
    except BaseException:
        pass


def _jsonable(value: Any) -> Any:
    if isinstance(value, Path):
        return str(value)
    if isinstance(value, Mapping):
        return {str(key): _jsonable(item) for key, item in value.items()}
    if isinstance(value, (tuple, list)):
        return [_jsonable(item) for item in value]
    if hasattr(value, "__dataclass_fields__"):
        return _jsonable(asdict(value))
    return value


def _unique(values: list[str]) -> list[str]:
    return list(dict.fromkeys(value for value in values if isinstance(value, str) and value))


__all__ = [
    "AbRunResult",
    "HarnessIdentity",
    "RoundResult",
    "SideResult",
    "VERDICT_PRECEDENCE",
    "run_ab",
]
