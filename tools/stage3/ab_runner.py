"""依序執行 Stage 3 凍結 manifest 指定的 A/B 案例：L1.5，以及 Linux 的 L2／L3 硬體層。"""

from __future__ import annotations

import hashlib
import io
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

from tools.stage3 import (
    ab_diff, ab_manifest, ab_verdict, bench_guard, dut_state, jsonio, l23_compare, proc, reason_codes, release_check,
    side_daemon, side_resources, suites,
)
from tools.stage3.ab_manifest import AbManifest, AbSide
from tools.stage3.proc import Runner, Spawner, run_cmd
from tools.stage3.reason_codes import HarnessError
from tools.stage3.release_check import PreStopSnapshot, ReleaseProbe, ReleaseResult
from tools.stage3.suites import SuiteRun


VERDICT_PRECEDENCE: tuple[str, ...] = ("FAIL", "BASELINE_INVALID", "INFRA_ERROR", "ABORTED", "PASS")
# 需要實體板的層：多了守門、bench 鎖、起停本側 daemon 與殘留清點（T6-2 L2／L3 接線設計 §2.1）。
_HARDWARE_LAYERS = ("l2", "l3")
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
    # 硬體層多出的事實（RN-4 的報告欄位由它投影）；L1.5 為 None，報告不會多出鍵。
    hardware: Mapping[str, Any] | None = None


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


# ---- 可信基底（2026-12-03「T6-1 第 11 輪」裁決第 1 項） ------------------------------------------
#
# 故障模型的可信基底只包含下列 journal 記帳原語；它們只做不呼叫外部程式、不做 I/O、不格式化任意
# 物件的簡單資料操作。基底內的一般例外（G）視為 T6 的 bug，不列入故障模型（另有「模型外的安全網」
# 測試：基底內注入 G 時最終不得為 PASS、報告仍寫出）；K／S 可能在任何時點非同步到達，由兩條結構
# 規則處理。清單以外的程式都屬於故障模型。
#
# 1. ``_EventJournal.emit``：配 seq、組好事件列（含內部鍵 ``_exception``／``_source_key``）後以單一
#    ``events.append`` 提交；``non_general``、``registered_sources``、停止 latch 皆由事件推導（R12-01）。
# 2. ``_EventJournal.record_interrupt``（經 ``_record_interrupt`` 呼叫）：「原始中斷」清單的追加
#    （只追加；一般例外不進清單）；``_EventJournal.first_interrupt`` 讀取最早的一個。
# 3. ``_emit_exception``／``_emit_candidate``／``_emit_observation``：依型別與接點規則組事件後呼叫
#    ``emit``；``_SideProgress.abort`` 只追加 abort 碼與固定 note。
# 4. ``_register_product_failure``／``_register_safety_finding``：先入冊 FAIL 事件、再登記來源列，
#    同一來源鍵只入冊一次、來源列只追加一次（結構規則二）。
# 5. 上述原語使用的純函式：``_safe_type_name``、``_harness_code``、``_exception_label``、
#    ``_system_exit_code``、``_append_finding``、``_append_unverified_safety``、``_finding_kind``。
#
# 結構規則一：每個會處理 K／S 的 except，第一個敘述就呼叫 ``_record_interrupt`` 把原物件追加到原始中斷
# 清單；``run_ab`` 最後重拋清單中最早的一個。原物件的事件若因入冊被打斷而沒有進 journal，共同出口
# （``_backfill_interrupts``）依清單補上 ``kind="exception_backfill"`` 事件，接點、輪、側、attempt 用
# 捕捉當下記下的值；補記事件另帶內部排序鍵（不公開），reducer 依原始發生順序而非補記的 seq 排序。
#
# 補登（2026-12-03 第 11 輪追認條件）：FAIL 事件入冊前被 K／S 打斷時，事後只以「依賴回傳後已保存、
# 已核實」的來源補登，用保存的回傳值本身、不重跑外部呼叫；同一來源鍵最多入冊一次。由補登路徑新入冊
# 的 FAIL 事件是 ``kind="finding_backfill"``（判定地位與 ``finding`` 相同，只用既有的公開鍵）；
# 正常路徑仍是 ``finding``。補記與補登事件的 seq 是記錄順序，先後以 decision 的 winner_seq／reason_seq 為準。


@dataclass
class _EventJournal:
    """單一追加事件序列。

    第 12 輪（R12-01）：``self.events.append(row)`` 是唯一的提交點。非一般例外、來源鍵、stop 都存在
    row 裡（例外與來源鍵是內部鍵 ``_exception``／``_source_key``，不公開），``non_general``、
    ``registered_sources``、``block_sides``／``stop_run`` 一律從 ``events`` 推導。append 之前到達的 K／S
    什麼都沒提交；append 之後到達的，全部已提交。latch 沒有不經事件的寫入點。
    """

    events: list[dict[str, Any]]
    # 原始中斷清單：(原物件, 接點, 輪, 側, attempt, 捕捉當下的事件數)；只追加，單一 append 即提交。
    interrupts: list[tuple[BaseException, str, int | None, str | None, int, int]] | None = None

    @classmethod
    def create(cls) -> "_EventJournal":
        return cls(events=[], interrupts=[])

    @property
    def non_general(self) -> list[tuple[int, BaseException]]:
        return [(row["seq"], row["_exception"]) for row in self.events if "_exception" in row]

    @property
    def registered_sources(self) -> set[tuple[Any, ...]]:
        return {row["_source_key"] for row in self.events if "_source_key" in row}

    @property
    def stop_run(self) -> bool:
        return any(row["stop"] == "stop_run" for row in self.events)

    @property
    def block_sides(self) -> bool:
        return any(row["stop"] in {"block_sides", "stop_run"} for row in self.events)

    def record_interrupt(
        self, exc: BaseException, point: str, round: int | None, side: str | None, attempt: int,
    ) -> None:
        if not isinstance(exc, Exception):
            assert self.interrupts is not None
            self.interrupts.append((exc, point, round, side, attempt, len(self.events)))

    @property
    def first_interrupt(self) -> BaseException | None:
        return self.interrupts[0][0] if self.interrupts else None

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
        order: tuple[int, int] | None = None,
        source_key: tuple[Any, ...] | None = None,
    ) -> dict[str, Any]:
        seq = len(self.events) + 1
        # 內部排序鍵 _order（不公開）：一般事件為 (seq, 0)；補記事件為 (捕捉當下的事件數, 1 + 清單位置)。
        row: dict[str, Any] = {
            "seq": seq, "kind": kind, "point": point, "round": round, "side": side, "attempt": attempt,
            "verdict": verdict, "reason_code": reason_code, "stop": stop, "cause_seq": cause_seq,
            "exception_type": _safe_type_name(exception) if exception is not None else None,
            "_reason_use": reason_use, "_order": order if order is not None else (seq, 0),
        }
        if isinstance(exception, SystemExit):
            has_code, code = _system_exit_code(exception)
            if has_code:
                row["exit_code"] = code
        if exception is not None and not isinstance(exception, Exception):
            row["_exception"] = exception
        if source_key is not None:
            row["_source_key"] = source_key
        # 唯一提交點（R12-01）：之前到達的中斷什麼都沒提交，之後到達的全部已提交。
        self.events.append(row)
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
    findings_attempted: bool = False
    findings_collected: bool = False
    found: Mapping[str, Any] | None = None
    findings_report_ref: str | None = None
    findings_registered: bool = False
    release_cause_seq: int | None = None
    # 收尾各步以「已進入外部呼叫」標記，而不是「T6 打算呼叫」：旗標在受保護的依賴呼叫內、
    # 進入外部函式前一刻才設定；結果也在同一個呼叫內先保存。T6 在進入前被打斷時，修補流程
    # 會補做；已進入的呼叫不重複，改依已保存的實際結果（或結果未知）記事件。
    match_paths_entered: bool = False
    match_paths: tuple[str, ...] | None = None
    snapshot_entered: bool = False
    verify_entered: bool = False
    release_result_recorded: bool = False
    cleanup_entered: bool = False
    cleanup_attempts: int = 0
    cleanup_returned: list[str] | None = None
    cleanup_failure: str | None = None
    cleanup_recorded: bool = False
    post_tree_entered: dict[str, bool] | None = None
    post_tree_value: dict[str, Any] | None = None
    post_tree_failure: dict[str, BaseException] | None = None
    post_tree_recorded: dict[str, bool] | None = None
    finalized: bool = False
    finish_owned: Callable[..., None] | None = None
    # 本側凍結案例；身分未通過時用來判斷哪些來源不受單案級違規影響。預設為空，等於全部列未核實。
    case_ids: tuple[str, ...] = ()
    # 以下只有硬體層使用（T6-2 L2／L3 接線設計 §2.6、§2.10）。旗標與結果的保存規則同上：
    # 進入外部函式前一刻才設「已進入」，結果在返回的同一敘述保存。
    layer: str = "l1.5"
    # 本側開始的 boot-relative ticks（裁決：每側在起 daemon 之前各取一次）；L1.5 沿用整場的值。
    started_ticks: int | None = None
    dut_clean: dict[str, Any] | None = None
    activate_entered: bool = False
    activate_failed: bool = False
    ownership: side_daemon.Ownership | None = None
    deactivation: side_daemon.Deactivation | None = None
    deactivate_attempts: int = 0
    deactivate_failure: str | None = None
    deactivate_recorded: bool = False
    stop_calls: int = 0
    listener_wait_s: float = 0.0
    survey: side_resources.Survey | None = None
    survey_attempts: int = 0
    resources_recorded: bool = False
    # 要不要保留 RUN_DIR：沒有決定過（None）就不刪；決定要刪時為空字串，要保留時為原因。
    retain_reason: str | None = None

    def __post_init__(self) -> None:
        if self.identity_violations is None:
            self.identity_violations = []
        if self.clean_violations is None:
            self.clean_violations = []
        if self.cleanup_violations is None:
            self.cleanup_violations = []
        if self.notes is None:
            self.notes = []
        if self.post_tree_entered is None:
            self.post_tree_entered = {}
        if self.post_tree_value is None:
            self.post_tree_value = {}
        if self.post_tree_failure is None:
            self.post_tree_failure = {}
        if self.post_tree_recorded is None:
            self.post_tree_recorded = {}

    def abort(self, code: str | None, note: str | None = None) -> None:
        if self.abort_code is None and code is not None:
            self.abort_code = code
        if note:
            assert self.notes is not None
            self.notes.append(note)

    @property
    def activation_outcome(self) -> str:
        """AC-4 判定表的「起 daemon 的結果」；被中斷或沒存下所有權都是「沒返回」。"""
        if not self.activate_entered:
            return side_daemon.NOT_ENTERED
        if self.ownership is not None:
            return side_daemon.STARTED
        return side_daemon.START_FAILED if self.activate_failed else side_daemon.NO_RETURN

    def deactivate_problems(self) -> list[str]:
        """停止結果的問題；空的才表示本側 daemon 已確認停止，或根本沒有起過。"""
        ended = self.deactivation
        problems: list[str] = []
        # 結果沒存下的那幾次 stop：daemon 可能正在停。重試看到「沒有人監聽」不能當成它自己結束。
        if self.stop_calls > (1 if ended is not None and ended.row == 2 else 0):
            problems += ["stop 已送出但等待被中斷，釋放未確認（其後的核對結果是重試時的狀態）"]
        if ended is None:
            problems += [f"deactivate result unavailable: {self.deactivate_failure or 'not attempted'}"]
        else:
            problems += [*ended.problems]
        return problems

    def resource_problems(self) -> list[str]:
        """殘留清點的問題；沒有清點結果就是查不清楚。"""
        if self.survey is None:
            return ["side resource scan unavailable (survey)"]
        return [*self.survey.problems]

    def hardware_facts(self) -> dict[str, Any] | None:
        """硬體層每側多出的事實，只取已保存的值；報告欄位由 ``_hardware_report`` 投影。L1.5 回 None。"""
        if self.layer not in _HARDWARE_LAYERS:
            return None
        return {
            "dut_clean": self.dut_clean,
            "activation_outcome": self.activation_outcome,
            "ownership": self.ownership,
            "deactivation": self.deactivation,
            "deactivate_recorded": self.deactivate_recorded,
            "deactivate_problems": self.deactivate_problems(),
            "listener_wait_s": self.listener_wait_s,
            "survey": self.survey,
            "resources_recorded": self.resources_recorded,
            "resource_problems": self.resource_problems(),
            "cleanup_returned": self.cleanup_returned,
            "retain_reason": self.retain_reason,
        }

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
            hardware=self.hardware_facts(),
        )


@dataclass
class _RoundProgress:
    round: int
    order: tuple[str, str]
    diff: dict[str, Any] | None = None
    result: RoundResult | None = None
    notes: list[str] | None = None
    completed: bool = False
    t7_rows: Any = None
    report_refs: dict[str, str] | None = None
    both_verified: bool = False
    started_at: str | None = None    # 本次執行的開始時間；硬體層逐案比較用它判斷登記豁免是否到期（CP-8）

    def __post_init__(self) -> None:
        if self.notes is None:
            self.notes = []


@dataclass
class _RunState:
    journal: _EventJournal
    sides: dict[tuple[int, str], _SideProgress]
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
            journal=_EventJournal.create(), sides={}, rounds=[], notes=[],
            product_failures=[], baseline_failures=[], unverified_failures=[],
            safety_violations=[], safety_findings=[],
        )

    def add_side(self, progress: _SideProgress) -> None:
        # 側別登錄只有一個狀態變更：順序由 dict 的插入順序決定（重新指派既有 key 時保留原位置），
        # 任何一行之前被打斷，side_results() 都不會因為「順序有、內容沒有」而失敗。
        key = (progress.round, progress.label)
        self.sides[key] = progress

    def side_results(self) -> list[SideResult]:
        return [self.sides[key].result() for key in self.sides]


_UNSET: Any = object()
# T7 列的 side（小寫）到報告側別標籤；只供查表，不修改。
_ROW_SIDE_LABELS: dict[str, str] = {"a": "A", "b": "B"}


def _safe_type_name(exc: BaseException) -> str:
    """例外型別名稱；只讀類別屬性，不呼叫例外物件的 __str__／__repr__。"""
    try:
        name = type(exc).__name__
    except Exception:  # noqa: BLE001 - 診斷文字不得再拋錯
        return "BaseException"
    return name if type(name) is str and name else "BaseException"


def _harness_code(exc: BaseException) -> str | None:
    """HarnessError 的受控原因碼；不讀 detail。

    2026-12-03 第 10 輪待決事項裁決第 1 項：code 必須是受控列舉，也就是在 HarnessError 建構時
    使用的同一份原因碼登錄表（``reason_codes``）內。屬性被改掉、子類別亂設或不在表內時回 None，
    報告只記型別名稱。
    """
    if not isinstance(exc, HarnessError):
        return None
    try:
        code = exc.__dict__.get("code")
        if type(code) is str and code in reason_codes._load_registry():
            return code
    except Exception:  # noqa: BLE001 - 診斷文字不得再拋錯
        return None
    return None


def _exception_label(exc: BaseException) -> str:
    """報告與診斷唯一允許的例外表示：型別名稱，加上 HarnessError 的受控原因碼。

    2026-12-03 裁決：報告任何欄位都不寫完整例外字串（含 HarnessError.detail），以免路徑、
    命令或密碼外洩；也不在 catch 內呼叫任意例外的 __str__／__repr__，避免診斷本身再拋錯。
    """
    name = _safe_type_name(exc)
    code = _harness_code(exc)
    return f"{name}({code})" if code is not None else name


def _diagnostic_message(exc: BaseException) -> str:
    """只用於 run_ab 最後拋給呼叫端的 RuntimeError（不寫入報告）：型別與受控碼，加上例外文字。

    例外的 __str__ 若自身拋一般例外，只回安全表示，不讓格式化取代原本的出口；K／S 不在此吞掉
    （結構規則一：會處理 K／S 的 except 必須先登記原物件，此處沒有 journal，因此不捕捉）。
    """
    label = _exception_label(exc)
    try:
        text = str(exc)
    except Exception:  # noqa: BLE001 - 診斷格式化不得改變 run_ab 的出口物件
        return label
    return f"{label}: {text}" if type(text) is str and text else label


def _system_exit_code(exc: SystemExit) -> tuple[bool, int | None]:
    """只接受整數或 None 的 SystemExit.code；字串 code 不入報告。"""
    try:
        code = exc.code
    except Exception:  # noqa: BLE001 - 診斷文字不得再拋錯
        return False, None
    if code is None or (isinstance(code, int) and not isinstance(code, bool)):
        return True, code
    return False, None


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
        code = _harness_code(exc) if harness_reason else None
        reason = code if code is not None else general_reason
        stop = "none" if general_stop in {"none", "round_only"} else general_stop
        event_reason_use = reason_use
    event = state.journal.emit(
        point, kind="exception", round=round, side=side, attempt=attempt,
        verdict=verdict, reason_code=reason, stop=stop, reason_use=event_reason_use,
        exception=exc,
    )
    if side_progress is not None and stop in {"block_sides", "stop_run"}:
        label = _exception_label(exc)
        side_note = f"{point} raised {label}"
        side_progress.abort(reason, side_note)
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
    stop: str = "none",
    reason_use: str = "run_only",
    kind: str = "value",
    cause_seq: int | None = None,
    side_progress: _SideProgress | None = None,
    source_key: tuple[Any, ...] | None = None,
) -> dict[str, Any]:
    event = state.journal.emit(
        point, kind=kind, round=round, side=side, attempt=attempt,
        verdict=verdict, reason_code=reason_code, stop=stop,
        reason_use=reason_use, cause_seq=cause_seq, source_key=source_key,
    )
    if side_progress is not None and stop in {"block_sides", "stop_run"}:
        side_progress.abort(reason_code)
    return event


_POST_TREE_POINTS = ("side.post_bundle_tree", "side.post_runtime_tree")
# 硬體層多出的收尾接點；結果沒存下時，衍生事件以它們為成因。不寫進 ``release_error``：那是釋放驗證自己的欄位。
_HARDWARE_FINISH_POINTS = ("side.deactivate", "side.resources")
# DT 的判定限制：reset 可能要透過受測 daemon 下命令，daemon 壞掉時會停在這裡，不能直接當成環境問題。
_DUT_CLEAN_LIMIT_NOTE = ("dut readiness depends on the daemon under test; read dut_clean before treating this as an "
                         "environment problem")


def _journal_count(
    state: _RunState, points: tuple[str, ...], round: int | None, side: str | None, kinds: tuple[str, ...],
) -> int:
    """以 journal 的唯一提交點判斷某段的事件是否已發出（旗標不是判斷是否重發的依據）。只讀；照一般程式被掃描。"""
    return sum(1 for row in state.journal.events
               if row["point"] in points and row["round"] == round and row["side"] == side
               and row["kind"] in kinds)


def _event_committed(
    state: _RunState, point: str, kind: str, attempt: int, cause_seq: int | None = None,
) -> bool:
    """以 journal 的唯一提交點判斷某個執行層事件（沒有輪、沒有側）是否已發出（R19-01：重入時不重發）。
    只讀；照一般程式被掃描。"""
    return any(row["point"] == point and row["kind"] == kind and row["attempt"] == attempt
               and row["cause_seq"] == cause_seq and row["round"] is None and row["side"] is None
               for row in state.journal.events)


def _abort_owed_note(progress: "_SideProgress", code: str, note: str, owed: int) -> None:
    """收尾段重入時的 abort：code 冪等；note 只補到「已提交事件數」那麼多則，不重複加入同一則。"""
    present = progress.notes.count(note) if progress.notes else 0
    progress.abort(code, note if present < owed else None)


def _record_interrupt(
    state: _RunState, exc: BaseException, point: str, round: int | None = None, side: str | None = None,
    attempt: int = 1,
) -> None:
    """可信基底：結構規則一，每個會處理 K／S 的 except 的第一個敘述。"""
    state.journal.record_interrupt(exc, point, round, side, attempt)


def _backfill_interrupts(state: _RunState) -> None:
    """共同出口：原始中斷清單中、事件沒有進 journal 的原物件，補記 ``exception_backfill`` 事件。

    補記規則（待設計稿確認）：接點、輪、側、attempt 用捕捉當下記下的值；K 為 ABORTED／ABORTED，
    其他非一般例外為 INFRA_ERROR／SUITE_INFRA_ERROR；stop_run；reason_use 依 E1／E2（有輪為
    round_abort，否則 run_only）。排序鍵是捕捉當下的事件數，使 reducer 依原始發生順序判定。
    """
    assert state.journal.interrupts is not None
    for index, (exc, point, round, side, attempt, position) in enumerate(list(state.journal.interrupts)):
        if any(recorded is exc for _seq, recorded in state.journal.non_general):
            continue
        keyboard = isinstance(exc, KeyboardInterrupt)
        state.journal.emit(
            point, kind="exception_backfill", round=round, side=side, attempt=attempt,
            verdict="ABORTED" if keyboard else "INFRA_ERROR",
            reason_code="HARNESS_ABORTED" if keyboard else "HARNESS_SUITE_INFRA_ERROR",
            stop="stop_run", reason_use="round_abort" if round is not None else "run_only",
            exception=exc, order=(position, 1 + index),
        )


def _finding_kind(backfill: bool) -> str:
    """可信基底：FAIL 來源事件的 kind；補登路徑新入冊者為 finding_backfill，判定地位與 finding 相同。"""
    return "finding_backfill" if backfill else "finding"


def _register_product_failure(
    state: _RunState, row: dict[str, Any], *, point: str, round: int | None, side: str | None,
    backfill: bool = False,
) -> bool:
    """可信基底：結構規則二，先入冊 FAIL 事件、再登記 product_failures 來源列；重試／修補不重複。

    ``backfill`` 由補登呼叫端傳入：只有來源鍵尚未入冊時才會新入冊，事件 kind 為 finding_backfill。"""
    key = ("product", row.get("side"), row.get("case"), row.get("source_ref"), row.get("round"))
    emitted = False
    if key not in state.journal.registered_sources:
        _emit_candidate(state, point, "FAIL", None, round=round, side=side, stop="none",
                        reason_use="finding", kind=_finding_kind(backfill), source_key=key)
        emitted = True
    _append_finding(state.product_failures, row)
    return emitted


def _register_safety_finding(
    state: _RunState, token: str, *, report_ref: str | None, point: str, round: int, side: str | None,
    backfill: bool = False,
) -> bool:
    """可信基底：結構規則二，先入冊安全 FAIL 事件、再登記 safety_violations／safety_findings。

    ``backfill`` 的意義同 ``_register_product_failure``。"""
    record = {"token": token, "round": round, "report_ref": report_ref}
    key = ("safety", token, round, report_ref)
    emitted = False
    if key not in state.journal.registered_sources:
        _emit_candidate(state, point, "FAIL", None, round=round, side=side, stop="none",
                        reason_use="finding", kind=_finding_kind(backfill), source_key=key)
        emitted = True
    if token not in state.safety_violations:
        state.safety_violations.append(token)
    if record not in state.safety_findings:
        state.safety_findings.append(record)
    return emitted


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
            call_kwargs: dict[str, Any] = dict(kwargs or {})
            value = function(*args, **call_kwargs)
        except BaseException as exc:  # noqa: BLE001 - 每個可觀測依賴邊界只在此配一次序號
            _record_interrupt(state, exc, point, round, side, attempt)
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

    euid = os.geteuid()
    if isinstance(euid, bool) or not isinstance(euid, int) or euid < 0:
        euid = None

    cap_eff: int | None = None
    for line in Path("/proc/self/status").read_text(encoding="ascii").splitlines():
        if line.startswith("CapEff:"):
            raw = line.partition(":")[2].strip()
            if re.fullmatch(r"[0-9A-Fa-f]+", raw):
                cap_eff = int(raw, 16)
            break
    return HarnessIdentity(platform="posix", euid=euid, cap_eff=cap_eff)


# 故障模型的中斷上限（收斂條件第 8 點：同一次 run 至多兩個 K／S）。「進入前被打斷」不消耗外部呼叫，所以
# 外部只執行 1 次的重做迴圈，要在兩個中斷全落在進入前時仍能呼叫到外部，嘗試上限必須是中斷數加 1。
# cleanup 的包裝嘗試與 finish_owned 的段落重做共用這個常數推導的上限；模型外（三個以上中斷）不保證。
_MODEL_MAX_INTERRUPTS = 2
_REDO_ATTEMPT_LIMIT = _MODEL_MAX_INTERRUPTS + 1
# 外部 cleanup 的實際呼叫上限（s3.md 第 14 輪第 4 項：每組最多呼叫 2 次；cleanup 可重入，第二次只補償「呼叫中被中斷」）。
_CLEANUP_CALL_LIMIT = 2


def _raised_in(exc: BaseException, code: Any) -> bool:
    """被呼叫者（`code` 那個函式）的 frame 是否出現在例外的 traceback 中。

    只要被呼叫者或它的下層 Python frame 拋出，traceback 就會經過被呼叫者的 frame；在呼叫者自己的行拋出
    （呼叫尚未發生）、在 `_call_dependency`／包裝的 frame 拋出，都不會。刻意不用「被呼叫者之後還有沒有下一節」：
    由 trace 函式或 Python 層的信號處理函式拋出的例外，traceback 末端會多一節處理函式自己的 frame，
    即使中斷其實落在進入前也有「下一節」。`code` 為 None（被呼叫者不是 Python 函式）時回 False。
    """
    if code is None:
        return False
    tb = exc.__traceback__
    while tb is not None:
        if tb.tb_frame.f_code is code:
            return True
        tb = tb.tb_next
    return False


def _cleanup_entries(
    state: _RunState, round_number: int, label: str, callee_code: Any, point: str = "side.cleanup",
) -> int:
    """本輪、本側外部 cleanup「已進入」的次數（純讀 journal）。硬體層的停止與清點以 ``point`` 共用同一算法。

    已進入外部：觀察到返回、一般例外（Exception），或 K／S 的 traceback 經過外部被呼叫者
    （`dut_state.cleanup_instance`，`callee_code` 為它的 code object）的 frame。
    在區域包裝自己的行、`_call_dependency`／`dependency` 包裝拋出屬進入前。
    同一敘述內「外部已返回、賦值未完成」的時窗屬已知限制四：多呼叫一次無害（cleanup 可重入）。
    """
    entered = 0
    for row in state.journal.events:
        if row["point"] != point or row["round"] != round_number or row["side"] != label:
            continue
        if row["kind"] == "observation":
            entered += 1
        elif row["kind"] == "exception":
            exc = row.get("_exception")
            if exc is None or _raised_in(exc, callee_code):
                entered += 1
    return entered


# 驅動迴圈各階段逸出例外的登記接點（R12-03）。
_DRIVER_POINTS = {
    "secure": "out_dir.secure",
    "main": "run.unhandled",
    "exit": "run.common_exit",
    "done": "run.common_exit",
}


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
    # 在安全目錄建立前完成 journal 配置，避免 SECURED 後仍有未保護的建構步驟；預安全階段的 K／S 也
    # 依結構規則一先登記到原始中斷清單（此階段沒有事件，最後重拋清單中最早的一個）。
    state = _RunState.create()
    # 驅動迴圈的跨階段狀態（R12-03、第 12 輪整條路徑掃描）：全部在任何中斷或 FAIL 可能存在之前初始化，
    # 之後的每一個敘述都在驅動迴圈的 try 之內。
    output = Path(out_dir)
    report_path = output / "ab-report.json"
    output_secured = False
    chmod_error: BaseException | None = None
    base_env: dict[str, str] = {}
    started_at = ""
    finished_at = ""
    tool_revision: str | None = None
    not_before: int | None = None
    identity_doc: dict[str, Any] = {"platform": None, "checked": False, "euid": None, "cap_eff": None}
    trees: dict[str, dict[str, str]] = {}
    stage3_context: dict[str, Any] | None = None
    selected_probe = probe
    planned_orders: tuple[tuple[str, str], ...] = ()
    round_results: list[RoundResult] | None = None
    files: list[dict[str, str]] = []
    inventory_error = True
    inventory_recorded = False
    inventory_outcome: dict[str, Any] = {}
    inventory_call_interrupt: dict[str, Any] | None = None
    inventory_interrupt: dict[str, Any] | None = None
    finished: dict[str, Any] = {}
    report_written = False
    report_failure: BaseException | None = None
    result: AbRunResult | None = None
    report_attempt = 0
    exit_done: set[str] = set()
    exit_reentries = 0
    # 硬體層才會用到的執行狀態。bench_lock 的 "file" 鍵存在就表示鎖檔開過，由共同出口負責放開。
    hardware = manifest.layer in _HARDWARE_LAYERS
    bench_settings: suites.BenchSettings | None = None
    bench_lock: dict[str, Any] = {}

    def secure_output() -> bool:
        """預安全階段：建立並證明輸出目錄。由驅動迴圈呼叫；其中逸出的例外由驅動迴圈的外層保護處理。"""
        nonlocal output, report_path, chmod_error, output_secured
        try:
            requested = Path(out_dir)
            output = requested.resolve()
            already_exists = os.path.lexists(str(requested))
        except BaseException as exc:
            _record_interrupt(state, exc, "out_dir.resolve")
            if not isinstance(exc, Exception):
                raise
            raise HarnessError("HARNESS_MANIFEST_INVALID", f"out_dir not secured: {_safe_type_name(exc)}") from exc
        if already_exists:
            raise HarnessError("HARNESS_MANIFEST_INVALID", "輸出目錄已存在")
        if output == root or root in output.parents:
            raise HarnessError("HARNESS_MANIFEST_INVALID", "輸出目錄必須位於 repo_root 之外")

        report_path = output / "ab-report.json"

        # ALLOCATED：mkdir 已成功。SECURED：以同一 inode 的 lstat 證明目錄、擁有者與權限。
        try:
            output.mkdir(mode=0o700, parents=True, exist_ok=False)
        except FileExistsError as exc:
            raise HarnessError("HARNESS_MANIFEST_INVALID", "輸出目錄已存在") from exc
        except BaseException as exc:
            _record_interrupt(state, exc, "out_dir.mkdir")
            if not isinstance(exc, Exception):
                raise
            raise HarnessError("HARNESS_MANIFEST_INVALID", f"out_dir not secured: {_safe_type_name(exc)}") from exc

        chmod_error = None
        allocated = None
        secured = None
        security_error: BaseException | None = None
        try:
            allocated = output.lstat()
        except BaseException as exc:
            _record_interrupt(state, exc, "out_dir.lstat")
            security_error = exc

        if allocated is not None and os.name == "posix":
            try:
                output.chmod(0o700)
            except BaseException as exc:
                _record_interrupt(state, exc, "out_dir.chmod")
                chmod_error = exc
                if security_error is None:
                    security_error = exc
        if allocated is not None:
            try:
                secured = output.lstat()
            except BaseException as exc:
                _record_interrupt(state, exc, "out_dir.lstat")
                if security_error is None:
                    security_error = exc

        output_secured = False
        if allocated is not None and secured is not None:
            try:
                output_secured = (
                    stat.S_ISDIR(secured.st_mode)
                    and not stat.S_ISLNK(secured.st_mode)
                    and allocated.st_dev == secured.st_dev
                    and allocated.st_ino == secured.st_ino
                    and (os.name != "posix" or (
                        secured.st_uid == os.geteuid() and stat.S_IMODE(secured.st_mode) == 0o700
                    ))
                )
            except BaseException as exc:
                _record_interrupt(state, exc, "out_dir.metadata")
                output_secured = False
                if security_error is None:
                    security_error = exc

        if not output_secured:
            # 只移除本次建立且仍是同一個空目錄；不接觸任何其他路徑。
            if allocated is not None:
                try:
                    current = output.lstat()
                    same_directory = (
                        stat.S_ISDIR(current.st_mode)
                        and not stat.S_ISLNK(current.st_mode)
                        and current.st_dev == allocated.st_dev
                        and current.st_ino == allocated.st_ino
                    )
                    if same_directory:
                        output.rmdir()
                except BaseException as exc:
                    _record_interrupt(state, exc, "out_dir.rmdir")
            first_interrupt = state.journal.first_interrupt
            if first_interrupt is not None:
                raise first_interrupt
            cause = security_error or OSError("security metadata mismatch")
            raise HarnessError("HARNESS_MANIFEST_INVALID", f"out_dir not secured: {_safe_type_name(cause)}") from cause
        return output_secured

    def acquire_bench_lock(lock_path: str) -> str | None:
        """LK-1：與引擎相同的鎖檔與做法。取得時回 None；別人持有時回受控原因，其他錯誤照常拋出。"""
        import fcntl  # 只有 POSIX 的硬體層會走到；Windows 也要能載入本模組

        bench_lock["path"] = lock_path
        Path(lock_path).parent.mkdir(parents=True, exist_ok=True)
        # 開檔的同一敘述就存下檔案物件：之後任何時刻被打斷，共同出口都看得到、放得開。
        # 有沒有關掉由檔案物件自己記住，重複關檔沒有作用，也不會關到已被重用的編號。
        bench_lock["file"] = io.FileIO(os.open(lock_path, os.O_RDWR | os.O_CREAT, 0o600), "r+")
        lock_file: io.FileIO = bench_lock["file"]
        try:
            fcntl.flock(lock_file, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            # 先關檔再放棄所有權：關檔之前被打斷，仍由共同出口關掉。
            lock_file.close()
            del bench_lock["file"]
            return "bench lock held by another process"
        descriptor = lock_file.fileno()
        opened = os.fstat(descriptor)
        bench_lock["device"] = opened.st_dev
        bench_lock["inode"] = opened.st_ino
        acquired_at = _timestamp(now)
        bench_lock["acquired_at"] = acquired_at
        return None

    def prepare_bench() -> None:
        """GT-2 與 LK-1：靜態預檢通過後才取鎖；兩者都在建立任何實例之前，不通過就停止全部側別。"""
        nonlocal bench_settings
        if state.journal.block_sides or state.journal.stop_run:
            return
        ok, prechecked, _ = _call_dependency(
            state, "run.hardware_precheck", _hardware_precheck, manifest,
            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
        )
        if not ok:
            return
        problems, settings = prechecked
        if problems or settings is None:
            _emit_candidate(state, "run.hardware_precheck", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                            stop="block_sides")
            state.notes.extend(problems)
            return
        bench_settings = settings
        ok, refused, _ = _call_dependency(
            state, "run.bench_lock", acquire_bench_lock, settings.lock_path,
            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
        )
        if not ok:
            refused_label = _exception_label(refused)
            state.notes.append(f"bench lock unavailable: {refused_label}")
            return
        if refused is not None:
            _emit_candidate(state, "run.bench_lock", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                            stop="block_sides")
            state.notes.append(refused)
            return
        # LK-3：只寫編號；真的把描述子交出去的只有引擎那一次呼叫（``proc.engine_run_options``）。
        descriptor = bench_lock["file"].fileno()
        base_env[proc.BENCH_LOCK_FD_ENV] = str(descriptor)

    def main_flow() -> None:
        """主流程。逸出的例外由驅動迴圈以 run.unhandled 入冊後轉進共同出口。"""
        nonlocal base_env, started_at, tool_revision, not_before, identity_doc, trees, stage3_context
        nonlocal selected_probe, planned_orders
        if chmod_error is not None:
            _emit_exception(state, "out_dir.chmod", chmod_error,
                            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
                            reason_use="run_only")
            state.notes.append("out_dir chmod failed; verified metadata permits report finalization")

        orders = [("A", "B")]
        if manifest.reverify.enabled:
            orders.append(("B", "A"))
        planned_orders = tuple(orders)

        ok, started, _ = _call_dependency(
            state, "run.started_at", _timestamp, now,
            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
        )
        if ok:
            started_at = started
        else:
            fallback_ok, fallback, _ = _call_dependency(
                state, "run.started_at_fallback", jsonio.utc_now_iso,
                general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
            )
            started_at = fallback if fallback_ok else ""
        base_env = dict(os.environ)
        ok, value, _ = _call_dependency(
            state, "run.context_copy", _copy_and_verify_candidate_context, manifest, output, state.notes,
            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
        )
        if ok:
            stage3_context, context_copy_complete = value
            if manifest.candidate_context is not None and not context_copy_complete:
                _emit_candidate(state, "run.context_copy", "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT",
                                stop="block_sides")

        if state.journal.stop_run:
            pass
        elif hardware and _hardware_gate_problems(manifest):
            state.notes.extend(_hardware_gate_problems(manifest))
            _emit_candidate(state, "run.hardware_gate", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                            stop="block_sides")
        else:
            ok, identity, _ = _call_dependency(
                state, "run.harness_identity", _harness_identity,
                general_reason="HARNESS_RELEASE_UNCONFIRMED", general_stop="block_sides",
            )
            identity_allowed = False
            if ok:
                projection_ok, projected_identity, _ = _call_dependency(
                    state, "run.identity_projection", _project_harness_identity, identity,
                    general_reason="HARNESS_RELEASE_UNCONFIRMED", general_stop="block_sides",
                )
                if projection_ok:
                    identity_doc, identity_allowed = projected_identity
                else:
                    identity_allowed = False
                if not identity_allowed:
                    state.notes.append("harness identity is root, privileged, or unavailable")
                    if projection_ok:
                        _emit_candidate(state, "run.harness_identity", "INFRA_ERROR",
                                        "HARNESS_RELEASE_UNCONFIRMED", stop="block_sides")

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
                    violations: list[str]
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
                        reason_code = _classify_frozen_violation(detail)
                        _emit_candidate(state, "run.verify_frozen", "INFRA_ERROR", reason_code,
                                        stop="block_sides")
                        state.notes.extend(_text(item) for item in violations)
                    elif ok:
                        _emit_observation(state, "run.verify_frozen")
                else:
                    ok = False
                    violations = []
                if ok and not state.journal.block_sides:
                    for side_index, side in enumerate(manifest.sides, start=1):
                        ok_tree, bundle, _ = _call_dependency(
                            state, "run.bundle_tree", ab_manifest.bundle_tree_sha256, side.bundle_dir,
                            attempt=side_index,
                            general_reason="HARNESS_MANIFEST_DRIFT", general_stop="block_sides",
                        )
                        ok_runtime, runtime, _ = _call_dependency(
                            state, "run.runtime_tree", ab_manifest.runtime_tree_sha256, side.bundle_dir,
                            attempt=side_index,
                            general_reason="HARNESS_MANIFEST_DRIFT", general_stop="block_sides",
                        )
                        if not ok_tree or not ok_runtime:
                            break
                        trees[side.label] = {"bundle_tree_sha256": bundle, "runtime_tree_sha256": runtime}

                if not state.journal.block_sides:
                    if not hardware:
                        state.notes.append("daemon_status_version not observed by bridge runner")
                    if selected_probe is None:
                        ok, selected, _ = _call_dependency(
                            state, "run.default_probe", release_check.default_probe,
                            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
                        )
                        if ok:
                            selected_probe = selected
                if hardware:
                    prepare_bench()

        if not state.journal.block_sides and not state.journal.stop_run:
            for round_number, order in enumerate(orders, start=1):
                round_progress = _RoundProgress(round_number, order, started_at=started_at)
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
                                trusted_pair_map=trusted_pair_map, bench=bench_settings,
                            )
                        except BaseException as exc:
                            _record_interrupt(state, exc, "runner.run_side_call", round_number, label)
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
                    if state.journal.block_sides or state.journal.stop_run:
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
                else:
                    try:
                        with _event_scope(round_number, None, "round.projection", 1):
                            round_result = _compare_round(
                                manifest, round_progress, this_sides, state, root, output, trusted_pair_map,
                            )
                    except BaseException as exc:
                        _record_interrupt(state, exc, "round.projection", round_number)
                        _emit_exception(
                            state, "round.projection", exc, round=round_number,
                            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
                            reason_use="run_only",
                        )
                        round_result = RoundResult(
                            round_number, order, round_progress.diff,
                            "ABORTED" if isinstance(exc, KeyboardInterrupt) else "INFRA_ERROR",
                            "HARNESS_ABORTED" if isinstance(exc, KeyboardInterrupt)
                            else "HARNESS_SUITE_INFRA_ERROR", tuple(round_progress.notes or ()),
                        )
                    round_progress.result = round_result
                    # 已取得的可信 diff／T7 列在入冊時被打斷：由已保存的來源補登 FAIL（不重跑外部呼叫；
                    # 新入冊者 kind=finding_backfill）。
                    try:
                        with _event_scope(round_number, None, "round.projection", 1):
                            _recover_round_sources(state, round_progress)
                    except BaseException as exc:
                        _record_interrupt(state, exc, "round.projection", round_number)
                        _emit_exception(
                            state, "round.projection", exc, round=round_number,
                            general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
                            reason_use="run_only",
                        )
                # Store the projection on the run object for final result/report compatibility.
                if state.journal.stop_run:
                    break
                if state.journal.block_sides:
                    break

    # 共同出口（I3、§5 出口 C）。以下每一段 T6 自有運算都包在 guard 內：任何例外先入冊，
    # 再繼續下一段，不得跳過實例修補、附件列冊或報告。
    def guard(
        point: str,
        function: Callable[[], None],
        *,
        retry_if: Callable[[], bool] | None = None,
    ) -> dict[str, Any] | None:
        """共同出口沒有外層總捕捉：catch 內的入冊若再被 K／S 打斷，也先登記原物件再續行。"""
        while True:
            try:
                function()
            except BaseException as exc:  # noqa: BLE001 - 收尾段的 T6 自有運算在此入冊後續行
                _record_interrupt(state, exc, point)
                retry_interrupted = not isinstance(exc, Exception)
                try:
                    event = _emit_exception(state, point, exc, general_reason="HARNESS_SUITE_INFRA_ERROR",
                                            general_stop="none", reason_use="run_only")
                except BaseException as nested:  # noqa: BLE001 - 入冊被打斷：由 _backfill_interrupts 補記
                    _record_interrupt(state, nested, point)
                    event = {"seq": None}
                    retry_interrupted = retry_interrupted or not isinstance(nested, Exception)
                if retry_if is not None and retry_interrupted and retry_if():
                    continue
                return event
            return None

    # _run_side 擁有 finally；run 持有的登記表是 T6 指令打斷該 finally 後的最後修補路徑。
    def repair_owned_sides() -> None:
        for progress in list(state.sides.values()):
            finish_owned = progress.finish_owned
            if progress.instance is None or progress.finalized or finish_owned is None:
                continue
            try:
                finish_owned("run.finish_owned_side")
            except BaseException as exc:  # noqa: BLE001 - 修補失敗入冊，續修下一側
                _record_interrupt(state, exc, "run.finish_owned_side", progress.round, progress.label)
                _emit_exception(state, "run.finish_owned_side", exc, round=progress.round,
                                side=progress.label, general_reason="HARNESS_SUITE_INFRA_ERROR",
                                general_stop="block_sides", reason_use="round_abort")


    def release_bench_lock() -> None:
        """LK-2：放開 bench 鎖；每一步都可重做。先解鎖再關檔，兩步之間被打斷也不會留下鎖。"""
        import fcntl

        lock_file: io.FileIO = bench_lock["file"]
        if not lock_file.closed:
            fcntl.flock(lock_file, fcntl.LOCK_UN)
            lock_file.close()
        released_at = _timestamp(now)
        bench_lock["released_at"] = released_at

    def bench_lock_pending() -> bool:
        return "file" in bench_lock and bench_lock.get("released_at") is None \
            and bench_lock.get("release_attempts", 0) < _REDO_ATTEMPT_LIMIT

    def call_bench_lock_release() -> None:
        while bench_lock_pending():
            attempt = bench_lock.get("release_attempts", 0) + 1
            bench_lock["release_attempts"] = attempt
            _call_dependency(
                state, "run.bench_lock_release", release_bench_lock,
                attempt=attempt,
                general_reason="HARNESS_RELEASE_UNCONFIRMED", general_stop="none",
            )

    def seal_incomplete_rounds() -> None:
        if state.journal.block_sides or state.journal.stop_run:
            return
        explained_rounds = {
            event.get("round") for event in state.journal.events
            if event.get("round") is not None and event.get("verdict") in VERDICT_PRECEDENCE
        }
        missing_rounds = [number for number in range(1, len(planned_orders) + 1)
                          if number not in explained_rounds]
        if missing_rounds:
            _emit_candidate(state, "run.run_incomplete", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                            stop="none", reason_use="run_only", kind="derived")
            state.notes.append("planned round has no recorded completion or failure event")


    # 依賴呼叫的成功觀測在 _call_dependency 的 try 之外；共同出口沒有外層總捕捉，因此每個呼叫
    # 也包在 guard 內，回傳值在受保護的呼叫內先保存，觀測失敗不會遺失結果或跳過報告。

    def project_round_results() -> list[RoundResult]:
        nonlocal round_results
        round_results = _project_round_results(state.rounds)
        return round_results



    def inventory() -> tuple[list[dict[str, str]], bool]:
        required = _required_output_paths(manifest, state.side_results(), output)
        inventory_outcome["value"] = _output_files(output, state.notes, required_paths=required)
        inventory_outcome["ok"] = True
        return inventory_outcome["value"]

    def call_inventory() -> None:
        ok = False
        value: Any = None
        event = None
        first_attempt = inventory_outcome.get("attempts", 0) + 1
        for attempt in range(first_attempt, 3):
            if "value" in inventory_outcome or inventory_outcome.get("terminal"):
                break
            inventory_outcome["attempted"] = True
            inventory_outcome["attempts"] = attempt
            ok, value, event = _call_dependency(
                state, "run.output_inventory", inventory,
                attempt=attempt,
                general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="none",
            )
            if "value" in inventory_outcome:
                inventory_outcome["ok"] = True
                break
            if ok:
                break
            if not isinstance(value, BaseException) or isinstance(value, Exception):
                # _call_dependency 已返回一般錯誤結果；這是已觀察到的終結結果，不因後續重入重做。
                inventory_outcome["terminal"] = True
                break
        if not ok:
            if "value" not in inventory_outcome:
                inventory_outcome.update(ok=False, error=value, event=event)
            else:
                # 列冊值已在依賴返回時保存；觀測中斷不覆蓋第一次完整結果。
                inventory_outcome["ok"] = True
                inventory_outcome["event"] = event


    def record_inventory() -> None:
        nonlocal files, inventory_error, inventory_recorded
        inventory_ok = inventory_outcome.get("ok")
        inventory_result = inventory_outcome.get("value")
        inventory_error_result = inventory_outcome.get("error")
        inventory_event = inventory_outcome.get("event")
        if inventory_ok is None and isinstance(inventory_result, tuple) and len(inventory_result) == 2:
            inventory_ok = inventory_outcome["ok"] = True
        if inventory_ok is None:
            # 列冊依賴根本沒有完成（呼叫前被 T6 自己打斷）：列冊未確認完整。
            files = []
            inventory_error = True
            state.notes.append("附件列冊未完成：not attempted")
            not_attempted_attempt = inventory_outcome.get("attempts", 1)
            not_attempted_cause = inventory_call_interrupt["seq"] if inventory_call_interrupt else None
            # R19-01：入冊被打斷後重做時，事件是否已發出以 journal 的唯一提交點判斷，不重發。
            if not _event_committed(state, "run.output_inventory_incomplete", "derived",
                                    not_attempted_attempt, not_attempted_cause):
                _emit_candidate(state, "run.output_inventory_incomplete", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                                stop="none", reason_use="run_only", kind="derived",
                                attempt=not_attempted_attempt, cause_seq=not_attempted_cause)
        elif inventory_ok:
            files = inventory_result[0]
            inventory_error = inventory_result[1]
            value_attempt = inventory_outcome.get("attempts", 1)
            # R19-01：同一筆列冊違規 value 事件只提交一次（A-17）；重做時以 journal 判斷。
            if inventory_error and not _event_committed(state, "run.output_inventory", "value", value_attempt):
                _emit_candidate(state, "run.output_inventory", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                                stop="none", reason_use="run_only",
                                attempt=value_attempt)
        else:
            exc = inventory_error_result
            files = []
            inventory_error = True
            label = _exception_label(exc)
            state.notes.append(f"附件列冊未完成：{label}")
            derived_attempt = (inventory_event["attempt"] if inventory_event is not None
                               else inventory_outcome.get("attempts", 1))
            derived_cause = inventory_event["seq"] if inventory_event is not None else None
            if not isinstance(exc, Exception) and not _event_committed(
                    state, "run.output_inventory_incomplete", "derived", derived_attempt, derived_cause):
                _emit_candidate(
                    state, "run.output_inventory_incomplete", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                    stop="none", reason_use="run_only", kind="derived",
                    attempt=derived_attempt, cause_seq=derived_cause,
                )
        inventory_recorded = True
        if inventory_error and not any("output file inventory" in note for note in state.notes):
            state.notes.append("output file inventory incomplete")



    def finish_timestamp() -> str:
        finished["primary_value"] = _timestamp(now)
        return finished["primary_value"]

    def fallback_timestamp() -> str:
        finished["fallback_value"] = jsonio.utc_now_iso()
        return finished["fallback_value"]

    def record_finished_at() -> None:
        if ("primary_value" not in finished and not finished.get("primary_failed")
                and finished.get("primary_attempts", 0) < 2):
            first_attempt = finished.get("primary_attempts", 0) + 1
            for primary_attempt in range(first_attempt, 3):
                finished["primary_attempts"] = primary_attempt
                ok = False
                value: Any = None
                _event = None
                ok, value, _event = _call_dependency(
                    state, "run.finished_at", finish_timestamp,
                    attempt=primary_attempt,
                    general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="none",
                )
                if "primary_value" in finished or ok:
                    break
                if isinstance(value, Exception):
                    finished["primary_failed"] = True
                    break
        if ("primary_value" not in finished
                and (finished.get("primary_failed") or finished.get("primary_attempts", 0) >= 2)
                and "fallback_value" not in finished
                and not finished.get("fallback_failed")
                and finished.get("fallback_attempts", 0) < 2):
            first_attempt = finished.get("fallback_attempts", 0) + 1
            for fallback_attempt in range(first_attempt, 3):
                finished["fallback_attempts"] = fallback_attempt
                ok = False
                value = None
                _event = None
                ok, value, _event = _call_dependency(
                    state, "run.finished_at_fallback", fallback_timestamp,
                    attempt=fallback_attempt,
                    general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="none",
                )
                if "fallback_value" in finished or ok:
                    break
                if isinstance(value, Exception):
                    finished["fallback_failed"] = True
                    break
        finished["sequence_complete"] = True

    def finished_retry_pending() -> bool:
        primary_pending = ("primary_value" not in finished and not finished.get("primary_failed")
                           and finished.get("primary_attempts", 0) < 2)
        fallback_pending = (
            "primary_value" not in finished
            and (finished.get("primary_failed") or finished.get("primary_attempts", 0) >= 2)
            and "fallback_value" not in finished
            and not finished.get("fallback_failed")
            and finished.get("fallback_attempts", 0) < 2
        )
        return primary_pending or fallback_pending



    def common_exit() -> None:
        """共同出口與報告迴圈。由驅動迴圈呼叫；被 K／S 打斷後重新進入時，已完成的段落以 exit_done 跳過、
        報告嘗試以 report_attempt 續算（最多兩次），不重做已完成的外部呼叫。"""
        nonlocal inventory_call_interrupt, inventory_interrupt, finished_at
        nonlocal report_written, report_failure, result, report_attempt
        if "repair" not in exit_done:
            guard("run.common_exit", repair_owned_sides)
            exit_done.add("repair")
        if "backfill" not in exit_done:
            guard("run.common_exit", lambda: _backfill_interrupts(state))
            exit_done.add("backfill")
        if bench_lock_pending():
            # 補做未完成的收尾之後才放開：那之前還可能要停本側 daemon。
            guard("run.common_exit", call_bench_lock_release, retry_if=bench_lock_pending)
        if "seal" not in exit_done:
            guard("run.common_exit", seal_incomplete_rounds)
            exit_done.add("seal")
        if "round_results" not in exit_done:
            projected_event = any(event["point"] == "run.round_results_projection"
                                  for event in state.journal.events)
            if round_results is None and not projected_event:
                guard("run.common_exit", lambda: _call_dependency(
                    state, "run.round_results_projection", project_round_results,
                    general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="none",
                ))
            exit_done.add("round_results")
        if "value" not in inventory_outcome and not inventory_outcome.get("terminal") \
                and inventory_outcome.get("attempts", 0) < 2:
            # guard 內已入冊／重試；返回值先以區域名稱接收，下一行再保存（第 14 輪：不把兩步塞進同一個敘述）。
            call_guard_result = guard(
                "run.common_exit", call_inventory,
                retry_if=lambda: "value" not in inventory_outcome
                and not inventory_outcome.get("terminal") and inventory_outcome.get("attempts", 0) < 2,
            )
            inventory_call_interrupt = call_guard_result
        if "inventory_call" not in exit_done:
            exit_done.add("inventory_call")
        if "inventory_record" not in exit_done and not inventory_recorded:
            record_guard_result = guard("run.common_exit", record_inventory)
            inventory_interrupt = record_guard_result
            exit_done.add("inventory_record")
        if "inventory_record" not in exit_done and inventory_recorded:
            exit_done.add("inventory_record")
        if "inventory_incomplete" not in exit_done:
            if inventory_interrupt is not None and not inventory_recorded:
                # 列冊結果的入冊本身被打斷：列冊未能確認完整，依實際未完成事實補 derived 事件。
                def record_inventory_incomplete() -> None:
                    nonlocal files
                    saved_inventory = inventory_outcome.get("value")
                    if (isinstance(saved_inventory, tuple) and len(saved_inventory) == 2
                            and isinstance(saved_inventory[0], list)):
                        files = saved_inventory[0]
                    else:
                        files = files if isinstance(files, list) else []
                    if (isinstance(saved_inventory, tuple) and len(saved_inventory) == 2
                            and bool(saved_inventory[1])):
                        saved_attempt = inventory_outcome.get("attempts", 1)
                        inventory_event_committed = any(
                            event.get("point") == "run.output_inventory"
                            and event.get("attempt") == saved_attempt
                            and event.get("verdict") == "INFRA_ERROR"
                            and event.get("kind") == "value"
                            for event in state.journal.events
                        )
                        if not inventory_event_committed:
                            _emit_candidate(
                                state, "run.output_inventory", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                                stop="none", reason_use="run_only", attempt=saved_attempt,
                            )
                    if not _event_committed(state, "run.output_inventory_incomplete", "derived", 1,
                                            inventory_interrupt["seq"]):
                        _emit_candidate(
                            state, "run.output_inventory_incomplete", "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR",
                            stop="none", reason_use="run_only", kind="derived", cause_seq=inventory_interrupt["seq"],
                        )
                    state.notes.append("output file inventory incomplete")

                guard("run.common_exit", record_inventory_incomplete)
            exit_done.add("inventory_incomplete")
        if "finished" not in exit_done:
            if not finished.get("sequence_complete"):
                guard("run.common_exit", record_finished_at, retry_if=finished_retry_pending)
            # 結束時間由已保存的來源值推導：主來源有值就用它，否則用 fallback（fallback 只在主來源沒有值時才會執行）。
            finished_value = finished.get("primary_value", finished.get("fallback_value"))
            finished_at = (finished_value if isinstance(finished_value, str) and finished_value else started_at)
            exit_done.add("finished")
        while report_attempt < 2 and not report_written:
            report_attempt += 1
            # 每次報告嘗試前，先補記入冊被打斷的原始中斷，判定與報告才看得到它們（結構規則一）。
            # R12-02：補記失敗算作本次報告嘗試失敗並消耗這次嘗試；G 以 run.report_backfill 入冊 INFRA，
            # K／S 先登記原物件再正常入冊（入冊被打斷時由下一次嘗試的補記補上），不得在補記未完成時寫報告。
            try:
                with _event_scope(None, None, "run.report_backfill", report_attempt):
                    _backfill_interrupts(state)
            except BaseException as exc:  # noqa: BLE001 - 補記失敗即算本次報告失敗
                _record_interrupt(state, exc, "run.report_backfill", attempt=report_attempt)
                report_failure = exc
                try:
                    _emit_exception(state, "run.report_backfill", exc, attempt=report_attempt,
                                    general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="none",
                                    reason_use="run_only")
                    label = _exception_label(exc)
                    state.notes.append(f"報告收尾第 {report_attempt} 次失敗：run.report_backfill: {label}")
                except BaseException as nested:  # noqa: BLE001 - 入冊被打斷：由下一次嘗試的補記補上
                    _record_interrupt(state, nested, "run.report_backfill", attempt=report_attempt)
                continue
            report_point = "run.result_reduce"
            try:
                with _event_scope(None, None, "run.result_reduce", report_attempt):
                    decision = _final_result(state.journal.events, planned_orders)
                _emit_observation(state, "run.result_reduce", attempt=report_attempt)
            except BaseException as exc:  # noqa: BLE001 - 第 report_attempt 次報告嘗試的投影失敗
                _record_interrupt(state, exc, "run.result_reduce", attempt=report_attempt)
                try:
                    _emit_exception(state, "run.result_reduce", exc, attempt=report_attempt,
                                    general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="none",
                                    reason_use="run_only")
                except BaseException as nested:  # noqa: BLE001 - 入冊被打斷：由 _backfill_interrupts 補記
                    _record_interrupt(state, nested, "run.result_reduce", attempt=report_attempt)
                try:
                    with _event_scope(None, None, "run.result_reduce_fallback", report_attempt):
                        # R17-V1：上面的入冊可能被打斷而未完成，fallback 重放前先補記原始中斷，
                        # 判定才看得到它們；補記失敗落在下方 except，消耗本次嘗試（同 run.report_backfill）。
                        _backfill_interrupts(state)
                        decision = _reduce_events(state.journal.events, planned_orders=planned_orders)
                except BaseException as fallback_exc:  # noqa: BLE001 - fallback 失敗即算本次報告失敗
                    _record_interrupt(state, fallback_exc, "run.result_reduce_fallback", attempt=report_attempt)
                    report_failure = fallback_exc
                    try:
                        _emit_exception(state, "run.result_reduce_fallback", fallback_exc,
                                        attempt=report_attempt, general_reason="HARNESS_SUITE_INFRA_ERROR",
                                        general_stop="none", reason_use="run_only")
                        label = _exception_label(fallback_exc)
                        state.notes.append(f"報告收尾第 {report_attempt} 次失敗：run.result_reduce_fallback: {label}")
                    except BaseException as nested:  # noqa: BLE001 - 入冊被打斷：由 _backfill_interrupts 補記
                        _record_interrupt(state, nested, "run.result_reduce_fallback", attempt=report_attempt)
                    continue

            report_point = "run.report_build"
            try:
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
                    bench_lock=_bench_lock_report(bench_lock),
                )
                with _event_scope(None, None, "run.report_build", report_attempt):
                    report = _build_report(
                        manifest, trees, stage3_context, state.side_results(), round_results or [],
                        events=state.journal.public_events(), decision=_decision_report(decision), **report_kwargs,
                    )
                _emit_observation(state, "run.report_build", attempt=report_attempt)
                report["events"] = state.journal.public_events()
                report["decision"] = _decision_report(decision)
                report_point = "run.report_dumps"
                with _event_scope(None, None, "run.report_dumps", report_attempt):
                    serialized = jsonio.dumps_report(report)
                report_point = "run.result_projection"
                with _event_scope(None, None, report_point, report_attempt):
                    result = AbRunResult(
                        decision.verdict, decision.reason_code, manifest.source_sha256,
                        tuple(state.side_results()), tuple(round_results or ()), report_path,
                    )
                _emit_observation(state, report_point, attempt=report_attempt)
                report_point = "run.report_atomic_write"
                with _event_scope(None, None, "run.report_atomic_write", report_attempt):
                    jsonio.atomic_write_text(report_path, serialized)
                report_written = True
                break
            except BaseException as exc:  # noqa: BLE001 - 組裝、序列化、寫入任一步失敗都計入本次嘗試
                _record_interrupt(state, exc, report_point, attempt=report_attempt)
                report_failure = exc
                try:
                    _emit_exception(
                        state, report_point, exc, attempt=report_attempt,
                        general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="none", reason_use="run_only",
                    )
                    # 只記接點與例外型別（R10-03／R10-04）：不呼叫例外的 __str__，也不把例外文字寫進報告。
                    label = _exception_label(exc)
                    state.notes.append(f"報告收尾第 {report_attempt} 次失敗：{report_point}: {label}")
                except BaseException as nested:  # noqa: BLE001 - 入冊被打斷：由 _backfill_interrupts 補記
                    _record_interrupt(state, nested, report_point, attempt=report_attempt)
                continue


    # 驅動迴圈（R12-03、第 12 輪整條路徑掃描）：預安全階段、主流程、共同出口與報告都在同一個 try 內。
    # 預安全階段逸出的例外：清單不空就重拋最早的原物件，否則照原樣傳出（有意拋出的 HarnessError）。
    # 主流程逸出者以 run.unhandled 入冊後轉進共同出口；共同出口逸出者以 run.common_exit 入冊後重新進入
    # 共同出口（已完成的段落不重做）。共同出口重新進入超過兩次即停止，改由下方的出口規則結束。
    phase = "secure"
    caught: list[BaseException] = []
    final_raise: BaseException | None = None
    while True:
        try:
            if caught:
                # 上一輪逸出到驅動迴圈的例外：except 本體只做登記（第一個敘述），其餘處理都在 try 內，
                # 處理期間再到達的中斷也由同一個 except 接住（第 12 輪補丁，雙注入 handler 掃描）。
                escaped = caught.pop()
                if not output_secured:
                    final_raise = state.journal.first_interrupt or escaped
                    break
                if phase == "secure":
                    # 安全證明狀態比階段標籤權威；安全目錄已成立就跳過主流程並走共同報告出口。
                    phase = "main"
                if phase == "main":
                    phase = "exit"
                    _emit_exception(state, "run.unhandled", escaped, general_reason="HARNESS_SUITE_INFRA_ERROR",
                                    general_stop="stop_run", reason_use="run_only")
                    label = _exception_label(escaped)
                    state.notes.append(f"A/B 執行器例外：{label}")
                else:
                    exit_reentries += 1
                    if exit_reentries > 2:
                        phase = "done"
                    _emit_exception(state, "run.common_exit", escaped, general_reason="HARNESS_SUITE_INFRA_ERROR",
                                    general_stop="none", reason_use="run_only")
            if phase == "secure":
                secure_output()
                phase = "main"
            if phase == "main":
                main_flow()
                phase = "exit"
            if phase == "exit":
                common_exit()
                phase = "done"
            break
        except BaseException as exc:  # noqa: BLE001 - 驅動迴圈：先登記原物件，再於下一輪的 try 內處理
            # 登記與暫存在同一個敘述內完成（list.append 是 C 呼叫，中間沒有 line 事件）。
            _record_interrupt(state, exc, _DRIVER_POINTS[phase]) or caught.append(exc)
    if final_raise is not None:
        # 預安全階段逸出：原始中斷清單不空就重拋最早的原物件，否則照原樣傳出（有意拋出的 HarnessError）。
        raise final_raise

    # 結構規則一：重拋原始中斷清單中最早的原物件（不是事件 seq 最早者；補記事件的 seq 較晚）。
    first_interrupt = state.journal.first_interrupt or state.journal.first_non_general
    if first_interrupt is not None:
        raise first_interrupt
    if not report_written or result is None:
        # 兩次都失敗且沒有非一般例外時，帶診斷的 RuntimeError 是唯一出口（I13）。它不是報告欄位；
        # 原例外文字以不會再拋錯的方式格式化，格式化失敗只留型別，不得蓋掉此出口（R10-03）。
        failure_text = _diagnostic_message(report_failure) if report_failure is not None else "unknown"
        diagnostics = "; ".join(_unique(state.notes))
        raise RuntimeError(f"ab-report.json 收尾失敗：{failure_text}；{diagnostics}") from report_failure
    return result


def _decision_report(decision: _Decision) -> dict[str, Any]:
    return {"verdict": decision.verdict, "reason_code": decision.reason_code,
            "winner_seq": decision.winner_seq, "reason_seq": decision.reason_seq}


def _project_round_results(rounds: list[_RoundProgress]) -> list[RoundResult]:
    """把已完成的輪進度投影成報告與結果介面使用的 RoundResult 清單。"""
    return [item.result for item in rounds if item.result is not None]


def _final_result(
    events: list[dict[str, Any]], planned_orders: tuple[tuple[str, str], ...] | None = None,
) -> _Decision:
    """以完整事件序列計算決策。"""
    return _reduce_events(events, planned_orders=planned_orders)


def _event_order(event: dict[str, Any]) -> tuple[int, int]:
    """發生順序：一般事件是 (seq, 0)；exception_backfill 補記事件依原始中斷清單放回原位置。"""
    order = event.get("_order")
    return order if isinstance(order, tuple) else (event["seq"], 0)


def _reduce_events(
    events: list[dict[str, Any]], *, planned_orders: tuple[tuple[str, str], ...] | None = None,
) -> _Decision:
    candidates = [event for event in events if event.get("verdict") in VERDICT_PRECEDENCE]
    if not candidates:
        # An explicit synthetic candidate prevents an empty event journal from looking like PASS.
        raise ValueError("event journal has no decision candidates")
    ranks = {verdict: index for index, verdict in enumerate(VERDICT_PRECEDENCE)}
    winner = min(candidates, key=lambda event: (ranks[event["verdict"]], _event_order(event)))
    verdict = winner["verdict"]
    reason_code = winner.get("reason_code")
    reason_seq = winner["seq"]
    if verdict == "PASS" and planned_orders is not None:
        pass_rounds = {
            event.get("round") for event in events
            if event.get("point") == "round.combine"
            and event.get("verdict") == "PASS"
            and event.get("_reason_use") == "round_combine"
        }
        expected_rounds = set(range(1, len(planned_orders) + 1))
        if not expected_rounds <= pass_rounds:
            raise ValueError("planned round lacks a completed PASS comparison")
    if verdict == "FAIL":
        same_round = [event for event in events if event.get("round") == winner.get("round")]
        aborts = [event for event in same_round if event.get("_reason_use") == "round_abort"]
        comparators = [event for event in same_round if event.get("_reason_use") == "round_comparator"]
        combines = [event for event in same_round if event.get("_reason_use") == "round_combine"
                    and event.get("verdict") == "FAIL"]
        if aborts:
            chosen = min(aborts, key=_event_order)
            reason_code, reason_seq = chosen.get("reason_code"), chosen["seq"]
        elif comparators:
            chosen = min(comparators, key=_event_order)
            reason_code, reason_seq = "HARNESS_COMPARATOR_ERROR", chosen["seq"]
        elif combines:
            chosen = min(combines, key=_event_order)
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
            # 只記接點與例外型別／受控原因碼；不把例外文字寫進報告（2026-12-03 裁決）。
            label = _exception_label(outcome[1])
            progress.notes.append(f"comparator failed: {point}: {label}")
        return outcome

    report_refs = {
        side.label: _report_ref(side.report_dir, out_dir, f"r{round_number}-{side.label}/report")
        for side in sides
    }
    both_verified = all(side.identity_verified for side in sides) and len(sides) == 2
    progress.report_refs = report_refs
    progress.both_verified = both_verified

    ok, required, _ = call("round.required_cases", "required_cases", ab_manifest.required_cases,
                           manifest, repo_root=root)
    if not ok:
        return _round_error_result(progress, state, None)
    required_case_ids, cases_by_id = required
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
    def compare_l15(*args: Any, **kwargs: Any) -> Any:
        # R12-04：diff 一返回就在同一敘述保存，觀測前後到達的 K／S 由 _recover_round_sources 依保存值補登。
        progress.diff = value = ab_diff.diff_l15(*args, **kwargs)
        return value

    def compare_cases(*args: Any, **kwargs: Any) -> Any:
        progress.diff = value = l23_compare.compare_cases(*args, **kwargs)
        return value

    # Stage 3 D-PR1（機制設計 r4 DP-1、DP-6、DP-7）：處置只取自 m.tools 凍結的處置檔，由比較器在 round.diff_l15
    # 依賴內經唯一 loader 讀出（runner 不直接呼叫 disposition 模組）；沒有凍結時比較器不授予任何 NA／VERDICT_ONLY 例外。
    if manifest.layer in _HARDWARE_LAYERS:
        # RN-2：L2／L3 逐案比較；之後的 collect_product_failures 與 combine 與 L1.5 共用。
        # 登記豁免的到期日以本次執行的開始時間判斷，兩輪一致（CP-8）。
        ok, diff, _ = call("round.compare_cases", "compare_cases", compare_cases,
                           a_side.report_dir, b_side.report_dir,
                           required_case_ids=required_case_ids, frozen_manifest=manifest,
                           frozen_cases=cases_by_id, registered_case_changes=case_change_map, now=progress.started_at)
    else:
        ok, diff, _ = call("round.diff_l15", "diff_l15", compare_l15,
                           a_side.report_dir, b_side.report_dir,
                           registered=registered, case_changes=case_change_map,
                           required_case_ids=required_case_ids,
                           rules_path=root / "contracts" / "ab_normalization.yaml",
                           frozen_manifest=manifest, frozen_cases=cases_by_id)
    if not ok:
        return _round_error_result(progress, state, None)
    progress.diff = diff
    # 設計 §3.5／§2.1：取得可信 diff 後立即保全已成立的 FAIL，不等 combine 成功。
    # T7 combine 的判定順序是「diff.safety_violations 非空 → FAIL」、「collect_product_failures
    # 有任一列 → FAIL」，兩者都先於 INFRA／BASELINE_INVALID 等判斷；因此提前入冊與 combine 的
    # 優先序一致。只在兩側身分都已驗證時保全（I7；比較區本來只在兩側無 abort 時進入）。
    if both_verified:
        _record_diff_safety(state, diff, round_number, report_refs)

    def collect_product_failures() -> list[dict[str, Any]]:
        # 可信 T7 列先保存，入冊若被打斷，輪結束後由 _recover_round_sources 補上（不重跑 T7）。
        layer = manifest.layer
        progress.t7_rows = rows = ab_verdict.collect_product_failures(layer, diff=diff, registered=registered)
        if both_verified:
            _register_t7_rows(state, rows, round_number, report_refs)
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


def _report_ref(report_dir: Path, out_dir: Path, fallback: str) -> str:
    """側別報告目錄相對 out_dir 的 POSIX 路徑；無法計算時用固定形狀，不讓投影拋錯。"""
    try:
        return Path(report_dir).relative_to(out_dir).as_posix()
    except Exception:  # noqa: BLE001 - 只影響 report_ref 文字
        return fallback


def _record_diff_safety(
    state: _RunState, diff: dict[str, Any], round_number: int, report_refs: dict[str, str], *, backfill: bool = False,
) -> None:
    """把 diff 已核實的安全來源立即入冊為 FAIL（與 T7 combine 讀取 safety_violations 的規則相同）。
    呼叫端負責確認兩側身分都已驗證；``backfill`` 由補登路徑傳入。"""
    rows = diff.get("safety_violations") if isinstance(diff, Mapping) else None
    if not isinstance(rows, list):
        return
    for token in rows:
        if not isinstance(token, str) or not token:
            continue
        source_token: str = token
        label = source_token.partition(":")[0]
        side = label if label in {"A", "B"} else None
        _register_safety_finding(state, token, report_ref=report_refs.get(side) if side is not None else None,
                                 point="round.diff_l15", round=round_number, side=side, backfill=backfill)


def _register_t7_rows(
    state: _RunState, rows: Any, round_number: int, report_refs: dict[str, str], *, backfill: bool = False,
) -> None:
    """T7 回傳的每一列都是判定成立的產品 FAIL，包括 source_refs.b 為 None 的 A 來源跨側差異
    （side="a"）。保留來源方向與該側報告位置；A 單側 suite FAIL 屬 diff 的 baseline_failures，
    不在此回傳值內，仍是 baseline。可重入：同一來源不重複入冊。"""
    listed_rows: list[dict[str, Any]] = rows if isinstance(rows, list) else []
    for row in listed_rows:
        side_value = row.get("side") if isinstance(row, Mapping) else None
        label = _ROW_SIDE_LABELS[side_value] if side_value in _ROW_SIDE_LABELS else None
        _register_product_failure(state, {
            **(row if isinstance(row, Mapping) else {"row": row}), "round": round_number,
            "report_ref": report_refs.get(label) if label is not None else None,
        }, point="round.collect_product_failures", round=round_number, side=label, backfill=backfill)


def _recover_round_sources(state: _RunState, progress: "_RoundProgress") -> None:
    """輪比較結束（含被打斷）後，以已保存的可信 diff／T7 列補登尚未入冊的 FAIL；不重跑外部呼叫。

    只補登已核實的來源：兩側身分都已驗證（I7）。已入冊的來源鍵跳過，新入冊者 kind=finding_backfill。"""
    if not progress.both_verified or progress.report_refs is None:
        return
    if progress.diff is not None:
        _record_diff_safety(state, progress.diff, progress.round, progress.report_refs, backfill=True)
    if progress.t7_rows is not None:
        _register_t7_rows(state, progress.t7_rows, progress.round, progress.report_refs, backfill=True)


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
    trees: dict[str, dict[str, str]],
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
    bench: suites.BenchSettings | None = None,
) -> SideResult:
    side = _side(manifest, label)
    hardware = manifest.layer in _HARDWARE_LAYERS
    progress = _SideProgress(label, side.role, round_number, out_dir / f"r{round_number}-{label}" / "report",
                             case_ids=tuple(manifest.case_ids), layer=manifest.layer, started_ticks=not_before)
    state.add_side(progress)
    release_points = {
        "side.release_match_paths", "side.snapshot", "side.verify_released", "side.cleanup",
        "side.post_bundle_tree", "side.post_runtime_tree",
    }

    def dependency(
        point: str, phase: str, function: Callable[..., Any], *args: Any,
        reason: str = "HARNESS_SUITE_INFRA_ERROR", stop: str = "block_sides",
        harness_reason: bool = False, kwargs: Mapping[str, Any] | None = None, attempt: int = 1,
    ) -> tuple[bool, Any]:
        ok, value, event = _call_dependency(
            state, point, function, *args, round=round_number, side=label, attempt=attempt,
            general_reason=reason, general_stop=stop,
            reason_use="round_abort" if stop in {"block_sides", "stop_run"} else "run_only",
            harness_reason=harness_reason, side_progress=progress, kwargs=kwargs,
        )
        if event is not None and (point in release_points or point in _HARDWARE_FINISH_POINTS):
            progress.release_cause_seq = event["seq"]
        if not ok and point in release_points:
            # 只記接點與例外型別／受控原因碼；HarnessError.detail 也不寫入報告（2026-12-03 裁決）。
            progress.release_error = f"{point} failed: {_exception_label(value)}"
        return ok, value

    def finish_owned(point: str = "side.finish_owned") -> None:
        """當側釋放與清理（設計 §3.4：每個步驟各自保護，不以一個 try 包住全部）。

        每一段都可重入：外部呼叫以「已進入」旗標避免重複，結果在受保護的呼叫內先保存。
        T6 自己在某段拋出時，先以 ``point`` 入冊（G 依本側收尾列：INFRA／SUITE_INFRA_ERROR、
        block_sides；K/S 依 E1／E2），立即重做該段；每段最多執行 ``_REDO_ATTEMPT_LIMIT`` 次
        （1 次加故障模型的兩個中斷），所以兩個中斷都從同一段逸出時，第三次仍會完整執行該段，
        不會走到放棄路徑。三個以上中斷（模型外的已知限制）才會放棄該段：放棄路徑只設旗標，
        該段應有的事件與外部呼叫（例如 cleanup）可能遺失。任何一段失敗都不跳過後面的釋放、清理與 tree 核對。
        """
        instance = progress.instance
        if instance is None or progress.finalized:
            return
        assert progress.post_tree_entered is not None and progress.post_tree_value is not None
        assert progress.post_tree_failure is not None and progress.post_tree_recorded is not None

        def stage_match_paths() -> None:
            if progress.match_paths_entered:
                return

            def normalized_match_paths() -> tuple[str, ...]:
                progress.match_paths_entered = True
                raw_paths = suites.release_match_paths(manifest, side)
                resolved_paths: list[str] = []
                for value in raw_paths:
                    resolved_paths += [os.path.realpath(value)]
                paths = tuple(resolved_paths)
                progress.match_paths = paths
                return paths

            match_ok, _ = dependency(
                "side.release_match_paths", "release_match_paths", normalized_match_paths,
                reason="HARNESS_RELEASE_UNCONFIRMED",
            )
            if not match_ok:
                progress.match_paths = None
                progress.release_error = progress.release_error or "release match paths unavailable"

        def abandon_match_paths() -> None:
            progress.match_paths_entered = True
            progress.match_paths = None
            progress.release_error = progress.release_error or "release match paths not attempted"

        def stage_snapshot() -> None:
            if progress.match_paths is None or progress.snapshot_entered:
                return
            match_paths = progress.match_paths

            def snapshot_endpoints() -> PreStopSnapshot:
                progress.snapshot_entered = True
                endpoint_path = Path(instance.report_dir) / suites.REPORT_ENDPOINTS
                snapshot = release_check.snapshot_from_endpoints(
                    endpoint_path, manifest.release, match_paths=match_paths,
                    clock=clock, not_before=not_before,
                )
                progress.pre_stop = snapshot
                return snapshot

            dependency("side.snapshot", "snapshot", snapshot_endpoints, reason="HARNESS_RELEASE_UNCONFIRMED")

        def abandon_snapshot() -> None:
            progress.snapshot_entered = True
            progress.release_error = progress.release_error or "release snapshot not attempted"

        def stage_verify() -> None:
            if progress.pre_stop is None or progress.verify_entered:
                return
            pre_stop = progress.pre_stop

            def verify_released() -> ReleaseResult:
                progress.verify_entered = True
                release_result = release_check.verify_released(
                    pre_stop, manifest.release, probe=probe, clock=clock, sleep=sleep,
                )
                progress.release = release_result
                return release_result

            dependency("side.verify_released", "verify_released", verify_released,
                       reason="HARNESS_RELEASE_UNCONFIRMED")

        def abandon_verify() -> None:
            progress.verify_entered = True
            progress.release_error = progress.release_error or "release verification not attempted"

        def stage_release_result() -> None:
            if progress.release is not None and progress.release.released:
                if not progress.release_result_recorded:
                    observed = _journal_count(state, ("side.release_result",), round_number, label, ("observation",))
                    if observed == 0:
                        _emit_observation(state, "side.release_result", round=round_number, side=label)
                    progress.release_result_recorded = True
                return
            if progress.release_error is None and progress.release is None:
                progress.release_error = "release snapshot or verification unavailable"
            if not progress.release_result_recorded:
                normal_false = progress.pre_stop is not None and progress.verify_entered \
                    and progress.release is not None and progress.release_error is None
                committed = _journal_count(state, ("side.release_result",), round_number, label,
                                           ("value", "derived"))
                if committed == 0:
                    _emit_candidate(
                        state, "side.release_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED",
                        round=round_number, side=label, stop="block_sides", reason_use="round_abort",
                        side_progress=progress, kind="value" if normal_false else "derived",
                        cause_seq=None if normal_false else progress.release_cause_seq,
                    )
                progress.release_result_recorded = True
            if progress.release is None:
                progress.release = _failed_release()
            owed = _journal_count(state, ("side.release_result",), round_number, label, ("value", "derived"))
            _abort_owed_note(progress, "HARNESS_RELEASE_UNCONFIRMED", "release unconfirmed", owed)

        def abandon_release_result() -> None:
            progress.release_result_recorded = True
            if progress.release is None:
                progress.release = _failed_release()

        def stage_cleanup() -> None:
            def cleanup_instance() -> list[str]:
                progress.cleanup_entered = True
                progress.cleanup_returned = [_text(item) for item in dut_state.cleanup_instance(instance)]
                return progress.cleanup_returned

            def may_call_cleanup() -> bool:
                # 是否（再）試只看事實：尚未觀察到返回、已進入外部 cleanup 的次數 < 上限（一般例外算一次進入；
                # 迴圈內遇一般例外不再試，段落重做時沿用既有行為，與 HEAD 相同）、
                # 包裝嘗試 < 上限（1 次加故障模型的兩個中斷）。「已進入外部」由 journal 與 traceback 推導，
                # 不用包裝層的計數：計數與實際呼叫之間必隔一個敘述邊界，兩個中斷都落在那裡就會零呼叫。
                if progress.cleanup_returned is not None or progress.cleanup_attempts >= _REDO_ATTEMPT_LIMIT:
                    return False
                entered = _cleanup_entries(
                    state, round_number, label, getattr(dut_state.cleanup_instance, "__code__", None))
                return entered < _CLEANUP_CALL_LIMIT

            cleanup_ok = True
            cleanup_value: Any = None
            while may_call_cleanup():
                progress.cleanup_attempts += 1
                cleanup_ok, cleanup_value = dependency(
                    "side.cleanup", "cleanup", cleanup_instance, reason="HARNESS_RELEASE_UNCONFIRMED",
                    attempt=progress.cleanup_attempts,
                )
                if cleanup_ok or not isinstance(cleanup_value, BaseException) \
                        or isinstance(cleanup_value, Exception):
                    break
            if not cleanup_ok:
                progress.cleanup_failure = _exception_label(cleanup_value)

        def abandon_cleanup() -> None:
            progress.cleanup_entered = True
            progress.cleanup_failure = progress.cleanup_failure or "not attempted"

        def stage_cleanup_result() -> None:
            if progress.cleanup_recorded:
                return
            if progress.cleanup_returned is not None:
                cleanup = progress.cleanup_returned
                progress.cleanup_violations = list(cleanup)
                if cleanup:
                    committed = _journal_count(state, ("side.cleanup_result",), round_number, label, ("value",))
                    if committed == 0:
                        _emit_candidate(
                            state, "side.cleanup_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED",
                            round=round_number, side=label, stop="block_sides", reason_use="round_abort",
                            side_progress=progress,
                        )
                    cleanup_note = "; ".join(cleanup)
                    owed = _journal_count(state, ("side.cleanup_result",), round_number, label, ("value",))
                    _abort_owed_note(progress, "HARNESS_RELEASE_UNCONFIRMED", cleanup_note, owed)
            else:
                # 已進入（或已放棄）外部 cleanup 卻沒有結果：不重複呼叫，記 cleanup 未完成的事實。
                failure = progress.cleanup_failure or "result unavailable"
                progress.cleanup_violations = [f"instance cleanup interrupted: {failure}"]
                committed = _journal_count(state, ("side.cleanup_result",), round_number, label, ("derived",))
                if committed == 0:
                    _emit_candidate(
                        state, "side.cleanup_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED",
                        round=round_number, side=label, stop="block_sides", reason_use="round_abort",
                        cause_seq=progress.release_cause_seq, kind="derived", side_progress=progress,
                    )
                progress.abort("HARNESS_RELEASE_UNCONFIRMED")
            progress.cleanup_recorded = True

        def abandon_cleanup_result() -> None:
            progress.cleanup_recorded = True

        def tree_stages(tree_point: str, function: Callable[[Path], str], key: str):
            def stage_call() -> None:
                if progress.post_tree_entered.get(tree_point):
                    return

                def tree_digest() -> str:
                    progress.post_tree_entered[tree_point] = True
                    digest = function(side.bundle_dir)
                    progress.post_tree_value[tree_point] = digest
                    return digest

                tree_ok, tree_value = dependency(tree_point, tree_point, tree_digest,
                                                 reason="HARNESS_MANIFEST_DRIFT")
                if not tree_ok:
                    progress.post_tree_failure[tree_point] = tree_value

            def abandon_call() -> None:
                progress.post_tree_entered[tree_point] = True

            def stage_record() -> None:
                if progress.post_tree_recorded.get(tree_point):
                    return
                current = progress.post_tree_value.get(tree_point, _UNSET)
                if current is not _UNSET:
                    if current != trees.get(label, {}).get(key):
                        committed = _journal_count(state, (tree_point,), round_number, label, ("value",))
                        if committed == 0:
                            _emit_candidate(
                                state, tree_point, "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT",
                                round=round_number, side=label, stop="block_sides", reason_use="round_abort",
                                side_progress=progress,
                            )
                        owed = _journal_count(state, _POST_TREE_POINTS, round_number, label, ("value",))
                        _abort_owed_note(progress, "HARNESS_MANIFEST_DRIFT", "bundle tree changed during side", owed)
                elif not isinstance(progress.post_tree_failure.get(tree_point), Exception):
                    # K/S 打斷、或已進入卻沒有結果：本次 tree 未核對（一般例外本身已是 DRIFT 候選）。
                    unverified_point = f"{tree_point}_unverified"
                    committed = _journal_count(state, (unverified_point,), round_number, label, ("derived",))
                    if committed == 0:
                        _emit_candidate(
                            state, unverified_point, "INFRA_ERROR", "HARNESS_MANIFEST_DRIFT",
                            round=round_number, side=label, stop="block_sides", reason_use="round_abort",
                            cause_seq=progress.release_cause_seq, kind="derived", side_progress=progress,
                        )
                    progress.abort("HARNESS_MANIFEST_DRIFT")
                progress.post_tree_recorded[tree_point] = True

            def abandon_record() -> None:
                progress.post_tree_recorded[tree_point] = True

            return (stage_call, abandon_call), (stage_record, abandon_record)

        def hardware_stages() -> list[tuple[Callable[[], None], Callable[[], None]]]:
            """硬體層的收尾段：快照、停止、釋放驗證、殘留清點、清理（設計 §2.1 第 9 列）。

            沒有進入 ``side_daemon.activate`` 的側不碰 UART：守門沒過就沒有取得保護，而釋放驗證會實際開啟裝置。
            那時只做停止判定（列 1，不送 stop）、清點與清理。段名用 ``hw_`` 開頭，與 L1.5 的 ``stage_`` 段分開稽核。
            """

            def may_enter(point: str, attempts: int, callee_code: Any) -> bool:
                """與 ``stage_cleanup`` 同一規則：包裝嘗試最多 3 次、外部呼叫最多 2 次，次數由 journal 推導。"""
                if attempts >= _REDO_ATTEMPT_LIMIT:
                    return False
                entered = _cleanup_entries(state, round_number, label, callee_code, point=point)
                return entered < _CLEANUP_CALL_LIMIT

            def hw_capture() -> None:
                if not progress.activate_entered or progress.match_paths is None or progress.snapshot_entered:
                    return
                match_paths = progress.match_paths

                def capture_snapshot() -> PreStopSnapshot:
                    progress.snapshot_entered = True
                    progress.pre_stop = snapshot = release_check.capture_pre_stop(
                        side.cli_exe, instance.env, manifest.release, daemon_exe=match_paths[0],
                        entry_scripts=match_paths[1:], endpoint=manifest.endpoint, run=run, probe=probe,
                        clock=clock, not_before=progress.started_ticks,
                    )
                    return snapshot

                dependency("side.snapshot", "snapshot", capture_snapshot, reason="HARNESS_RELEASE_UNCONFIRMED")

            def hw_deactivate() -> None:
                def watched_run(*args: Any, **kwargs: Any) -> Any:
                    # ``deactivate`` 只用 run 送 stop；送出前先記，送出後被打斷才看得出來。
                    progress.stop_calls += 1
                    return run(*args, **kwargs)

                def watched_sleep(seconds: float) -> None:
                    began = clock()
                    sleep(seconds)
                    ended_at = clock()
                    progress.listener_wait_s += max(ended_at - began, 0.0)

                def deactivate_daemon() -> side_daemon.Deactivation:
                    argv = ab_manifest.render_argv(side.deactivate_argv, daemon_values)
                    progress.deactivation = ended = side_daemon.deactivate(
                        progress.activation_outcome, argv=argv, env=instance.env, endpoint=manifest.endpoint,
                        not_before=progress.started_ticks, listener=side_listener, probe=probe,
                        match_paths=progress.match_paths or (), run=watched_run, clock=clock, sleep=watched_sleep,
                    )
                    return ended

                while progress.deactivation is None and may_enter(
                    "side.deactivate", progress.deactivate_attempts, getattr(side_daemon.deactivate, "__code__", None),
                ):
                    progress.deactivate_attempts += 1
                    stop_ok, stop_value = dependency(
                        "side.deactivate", "deactivate", deactivate_daemon, reason="HARNESS_RELEASE_UNCONFIRMED",
                        attempt=progress.deactivate_attempts,
                    )
                    if stop_ok:
                        break
                    stop_failure = _exception_label(stop_value)
                    progress.deactivate_failure = stop_failure
                    if isinstance(stop_value, Exception):
                        break

            def abandon_deactivate() -> None:
                progress.deactivate_failure = progress.deactivate_failure or "not attempted"

            def hw_deactivate_result() -> None:
                if progress.deactivate_recorded:
                    return
                problems = progress.deactivate_problems()
                if problems:
                    committed = _journal_count(state, ("side.deactivate_result",), round_number, label,
                                               ("value", "derived"))
                    if committed == 0:
                        _emit_candidate(
                            state, "side.deactivate_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED",
                            round=round_number, side=label, stop="block_sides", reason_use="round_abort",
                            side_progress=progress, kind="value" if progress.deactivation is not None else "derived",
                            cause_seq=None if progress.deactivation is not None else progress.release_cause_seq,
                        )
                    owed = _journal_count(state, ("side.deactivate_result",), round_number, label,
                                          ("value", "derived"))
                    _abort_owed_note(progress, "HARNESS_RELEASE_UNCONFIRMED", "; ".join(problems), owed)
                progress.deactivate_recorded = True

            def abandon_deactivate_result() -> None:
                progress.deactivate_recorded = True

            def hw_release_result() -> None:
                if progress.activate_entered:
                    stage_release_result()
                elif not progress.release_result_recorded:
                    progress.abort(None, "release not verified: the side daemon was never started")
                    progress.release_result_recorded = True

            def hw_resources() -> None:
                def survey_resources() -> side_resources.Survey:
                    progress.survey = found = side_resources.survey(
                        resource_tag, not_before=progress.started_ticks, clock=clock, sleep=sleep,
                        containers=manifest.layer == "l3", run=run, tmux_sockets=tmux_sockets,
                        report_roots=report_roots,
                    )
                    return found

                side_env = dict(instance.env)
                resource_tag = side_env.get("SW_STAGE3_RESOURCE_TAG")
                run_dir = side_env.get("SERIALWRAP_RUN_DIR")
                tmux_sockets = [f"{run_dir}/tmux.sock"] if run_dir else []
                home = side_env.get("HOME")
                # 只有 L2 的 TestPilot 把來源報告寫在 HOME 下；沒有 HOME 時 adapter 不會啟動引擎。
                report_roots = [f"{home}/b-log/regression-reports"] if home and manifest.layer == "l2" else []
                # 清點只讀，被打斷就再做一次。
                while progress.survey is None and may_enter(
                    "side.resources", progress.survey_attempts, getattr(side_resources.survey, "__code__", None),
                ):
                    progress.survey_attempts += 1
                    survey_ok, survey_value = dependency(
                        "side.resources", "resources", survey_resources, reason="HARNESS_RELEASE_UNCONFIRMED",
                        attempt=progress.survey_attempts,
                    )
                    if survey_ok or isinstance(survey_value, Exception):
                        break

            def abandon_resources() -> None:
                progress.survey_attempts = _REDO_ATTEMPT_LIMIT

            def hw_resources_result() -> None:
                if progress.resources_recorded:
                    return
                problems = progress.resource_problems()
                # RS-5：先決定要不要保留，再入冊；入冊被打斷時，清理段也已經看得到決定。
                reasons = list(problems)
                if progress.deactivate_problems():
                    reasons += ["side daemon stop not confirmed"]
                if progress.activate_entered and (progress.release is None or not progress.release.released):
                    reasons += ["release not confirmed"]
                retain_reason = "; ".join(reasons)
                progress.retain_reason = retain_reason
                if problems:
                    committed = _journal_count(state, ("side.resources_result",), round_number, label,
                                               ("value", "derived"))
                    if committed == 0:
                        _emit_candidate(
                            state, "side.resources_result", "INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED",
                            round=round_number, side=label, stop="block_sides", reason_use="round_abort",
                            side_progress=progress, kind="value" if progress.survey is not None else "derived",
                            cause_seq=None if progress.survey is not None else progress.release_cause_seq,
                        )
                    owed = _journal_count(state, ("side.resources_result",), round_number, label,
                                          ("value", "derived"))
                    _abort_owed_note(progress, "HARNESS_RELEASE_UNCONFIRMED", "; ".join(problems), owed)
                progress.resources_recorded = True

            def abandon_resources_result() -> None:
                progress.resources_recorded = True

            def hw_cleanup() -> None:
                if progress.retain_reason == "":
                    stage_cleanup()
                    return
                # 有殘留、釋放未確認，或清點段沒有走到決定：保留 RUN_DIR，裡面的 socket 是人工清理的入口。
                reason = progress.retain_reason or "side resources not accounted for"

                def retain_run_dir() -> list[str]:
                    progress.cleanup_entered = True
                    progress.cleanup_returned = [
                        _text(item) for item in dut_state.cleanup_instance(instance, retain_reason=reason)]
                    return progress.cleanup_returned

                # 這個呼叫只查詢、不刪除，被打斷就再做一次。
                while progress.cleanup_returned is None and may_enter(
                    "side.cleanup", progress.cleanup_attempts, getattr(dut_state.cleanup_instance, "__code__", None),
                ):
                    progress.cleanup_attempts += 1
                    kept_ok, kept_value = dependency(
                        "side.cleanup", "cleanup", retain_run_dir, reason="HARNESS_RELEASE_UNCONFIRMED",
                        attempt=progress.cleanup_attempts,
                    )
                    if kept_ok:
                        break
                    kept_failure = _exception_label(kept_value)
                    progress.cleanup_failure = kept_failure
                    if isinstance(kept_value, Exception):
                        break

            return [
                (stage_match_paths, abandon_match_paths),
                (hw_capture, abandon_snapshot),
                (hw_deactivate, abandon_deactivate),
                (hw_deactivate_result, abandon_deactivate_result),
                (stage_verify, abandon_verify),
                (hw_release_result, abandon_release_result),
                (hw_resources, abandon_resources),
                (hw_resources_result, abandon_resources_result),
                (hw_cleanup, abandon_cleanup),
                (stage_cleanup_result, abandon_cleanup_result),
                *tree_stages("side.post_bundle_tree", ab_manifest.bundle_tree_sha256, "bundle_tree_sha256"),
                *tree_stages("side.post_runtime_tree", ab_manifest.runtime_tree_sha256, "runtime_tree_sha256"),
            ]

        stages = [
            (stage_match_paths, abandon_match_paths),
            (stage_snapshot, abandon_snapshot),
            (stage_verify, abandon_verify),
            (stage_release_result, abandon_release_result),
            (stage_cleanup, abandon_cleanup),
            (stage_cleanup_result, abandon_cleanup_result),
            *tree_stages("side.post_bundle_tree", ab_manifest.bundle_tree_sha256, "bundle_tree_sha256"),
            *tree_stages("side.post_runtime_tree", ab_manifest.runtime_tree_sha256, "runtime_tree_sha256"),
        ]
        if hardware:
            stages = hardware_stages()
        for stage, abandon in stages:
            for stage_attempt in range(1, _REDO_ATTEMPT_LIMIT + 1):
                try:
                    stage()
                    break
                except BaseException as exc:  # noqa: BLE001 - T6 自有收尾運算：入冊後重做一次
                    _record_interrupt(state, exc, point, round_number, label, stage_attempt)
                    event = _emit_exception(
                        state, point, exc, round=round_number, side=label, attempt=stage_attempt,
                        general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
                        reason_use="round_abort", side_progress=progress,
                    )
                    progress.release_cause_seq = event["seq"]
            else:
                abandon()
        progress.finalized = True

    progress.finish_owned = finish_owned

    daemon_values = {"cli_exe": str(side.cli_exe), "endpoint": manifest.endpoint}

    def side_listener(endpoint: str, *, not_before: int | None) -> side_daemon.Listener:
        """AC-2：以本側宣告的實作核對監聽者；``side_daemon`` 只給 endpoint 與本側開始時間。"""
        return side_daemon.listener(endpoint, manifest=side.manifest_doc, bundle_root=side.bundle_dir,
                                    not_before=not_before)

    def collect_findings_once() -> None:
        """身分驗證完成（或 suite 已進入）後、釋放前的單側純讀取保全；只做一次。"""
        if not progress.suite_entered or progress.findings_attempted:
            return
        progress.findings_attempted = True
        try:
            with _event_scope(round_number, label, "side.collect_findings_projection", 1):
                _collect_findings(state, progress, required_case_ids, out_dir)
        except BaseException as exc:  # noqa: BLE001 - T6 投影失敗入冊後仍收尾
            _record_interrupt(state, exc, "side.collect_findings_projection", round_number, label)
            non_general = not isinstance(exc, Exception)
            _emit_exception(
                state, "side.collect_findings_projection", exc, round=round_number, side=label,
                general_reason="HARNESS_COMPARATOR_ERROR", general_stop="none",
                reason_use="round_abort" if non_general else "run_only", side_progress=progress,
            )
        # 已取得的可信來源在入冊時被打斷：由已保存的結果補登（同一來源不重複入冊；新入冊者
        # kind=finding_backfill），不重跑外部呼叫；身分未驗證時仍只保留為未驗證診斷。
        if progress.found is not None and not progress.findings_registered:
            try:
                with _event_scope(round_number, label, "side.collect_findings_projection", 1):
                    _register_side_findings(state, progress, progress.found,
                                            progress.findings_report_ref or "", backfill=True)
            except BaseException as exc:  # noqa: BLE001 - 補登失敗入冊後仍收尾
                _record_interrupt(state, exc, "side.collect_findings_projection", round_number, label)
                _emit_exception(
                    state, "side.collect_findings_projection", exc, round=round_number, side=label,
                    general_reason="HARNESS_COMPARATOR_ERROR", general_stop="none",
                    reason_use="round_abort" if not isinstance(exc, Exception) else "run_only",
                    side_progress=progress,
                )

    started_ok = False
    try:
        started_ok, started = dependency("side.started_at", "started_at", _timestamp, now,
                                         reason="HARNESS_SUITE_INFRA_ERROR")
        progress.started_at = started if started_ok else ""

        if not state.journal.block_sides and not state.journal.stop_run:
            violations: list[str]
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

        if not state.journal.block_sides and not state.journal.stop_run:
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

        if hardware and not state.journal.block_sides and not state.journal.stop_run:
            # 監聽者核對與殘留清點都要知道本側何時開始：每側各取一次，不沿用整場起點，否則前一側的行程會被當成本側。
            # 取不到就證明不了監聽者是本側的（起得來也停不掉），所以不建實例、不起 daemon。
            def side_start_ticks() -> int:
                ticks = release_check.boot_ticks_now()
                if ticks is None:
                    raise HarnessError("HARNESS_RELEASE_UNCONFIRMED", "side start time unavailable")
                progress.started_ticks = ticks
                return ticks

            dependency("side.boot_ticks", "boot_ticks", side_start_ticks, reason="HARNESS_RELEASE_UNCONFIRMED",
                       harness_reason=True)

        if not state.journal.block_sides and not state.journal.stop_run:
            def acquire_instance() -> dut_state.Instance:
                # 設計 §3.3：取得 instance 的同一個受保護呼叫內先登記所有權，之後任何 T6 觀測
                # 失敗都由本側 finally 或共同出口看見並收尾（R10-02）。依賴返回與所有權登記在同一敘述
                # 保存（R12-04）；後續清理依 progress.instance 判斷。
                progress.instance = created = dut_state.fresh_instance(
                    manifest, side, round=round_number, base_dir=out_dir, base_env=base_env,
                )
                progress.report_dir = created.report_dir
                return created

            dependency("side.fresh_instance", "fresh_instance", acquire_instance,
                       reason="HARNESS_DUT_NOT_CLEAN", harness_reason=True)

        instance = progress.instance
        if hardware and instance is not None and not state.journal.block_sides and not state.journal.stop_run:
            assert bench is not None
            guard_ok, clearance = dependency(
                "side.bench_guard", "bench_guard", bench_guard.check, manifest.layer,
                reason="HARNESS_SUITE_INFRA_ERROR", harness_reason=True,
                kwargs={"endpoint": manifest.endpoint, "device_paths": manifest.release.device_paths,
                        "boards": bench.boards, "cross_os_probe_argv": bench.cross_os_probe_argv,
                        "usbipd_exe": bench.usbipd_exe, "probe": probe, "run": run},
            )
            if guard_ok:
                progress.notes.extend(clearance.notes)

        if hardware and instance is not None and not state.journal.block_sides and not state.journal.stop_run:
            directory_notes: list[str] = []

            def activate_daemon() -> side_daemon.Ownership:
                found_notes = _endpoint_directory_notes(manifest.endpoint)
                directory_notes.extend(found_notes)
                argv = ab_manifest.render_argv(side.activate_argv, daemon_values)
                progress.activate_entered = True
                progress.ownership = owned = side_daemon.activate(
                    argv, env=instance.env, endpoint=manifest.endpoint, not_before=progress.started_ticks,
                    listener=side_listener, run=run,
                )
                return owned

            started_daemon, activate_value = dependency(
                "side.activate", "activate", activate_daemon, reason="HARNESS_SUITE_INFRA_ERROR", harness_reason=True,
            )
            progress.activate_failed = not started_daemon and isinstance(activate_value, Exception)
            progress.notes.extend(directory_notes)

        if instance is not None and not state.journal.block_sides and not state.journal.stop_run:
            clean_options: dict[str, Any] = {}
            if hardware:
                # 由 verify_clean 逐段填入；中途被打斷或失敗時，報告仍看得到停在哪一段。
                progress.dut_clean = {}
                clean_options["dut_clean"] = progress.dut_clean
            ok, violations = dependency(
                "side.verify_clean", "verify_clean", dut_state.verify_clean,
                manifest, instance, side, reason="HARNESS_DUT_NOT_CLEAN",
                harness_reason=True, kwargs={"run": run, "clock": clock, "sleep": sleep, **clean_options},
            )
            if ok:
                progress.clean_violations = list(violations)
                if violations:
                    _emit_candidate(state, "side.verify_clean", "INFRA_ERROR", "HARNESS_DUT_NOT_CLEAN",
                                    round=round_number, side=label, stop="block_sides",
                                    reason_use="round_abort", side_progress=progress)
                    progress.abort("HARNESS_DUT_NOT_CLEAN", "; ".join(_text(item) for item in violations))
                    if hardware:
                        progress.abort(None, _DUT_CLEAN_LIMIT_NOTE)

        if instance is not None and not state.journal.block_sides and not state.journal.stop_run:
            def run_suite() -> SuiteRun:
                progress.suite_entered = True
                return suites.run_side(manifest, side, instance, run=run, spawn=spawn, now=now,
                                       probe=probe, not_before=progress.started_ticks, clock=clock)

            suite_run: SuiteRun
            ok, suite_run = dependency(
                "side.suite", "suite", run_suite, reason="HARNESS_SUITE_INFRA_ERROR", harness_reason=True,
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
                if not state.journal.stop_run:
                    identity_violations: list[str]
                    identity_ok, identity_violations = dependency(
                        "side.verify_identity", "verify_identity", suites.verify_run_identity,
                        manifest, side, suite_run, reason="HARNESS_ARTIFACT_MISMATCH",
                        kwargs={"expected_trees": trees[label]},
                    )
                    checked = True
                    if hardware and identity_ok:
                        # RN-3：一案都沒跑時核對函式回空清單，那不是「核對通過」。
                        checked_ok, checked = dependency(
                            "side.identity_checked", "identity_checked", suites.identity_checked,
                            manifest, side, suite_run, reason="HARNESS_ARTIFACT_MISMATCH",
                        )
                        if checked_ok and checked is not True:
                            progress.abort(None, "identity not checked: no case was executed on this side")
                        checked = checked_ok and checked is True
                    if identity_ok:
                        progress.identity_violations = list(identity_violations)
                        progress.identity_verified = not identity_violations and checked
                        if identity_violations:
                            _emit_candidate(state, "side.verify_identity", "INFRA_ERROR", "HARNESS_ARTIFACT_MISMATCH",
                                            round=round_number, side=label, stop="block_sides",
                                            reason_use="round_abort", side_progress=progress)
                            progress.abort("HARNESS_ARTIFACT_MISMATCH", "; ".join(identity_violations))

        collect_findings_once()
    except BaseException as exc:  # noqa: BLE001 - 持有期間 T6 自有運算的例外：先入冊，再收尾
        # 依賴本身的例外已由 _call_dependency 在各接點入冊；能到這裡的是 T6 自己的觀測或投影
        # （設計 §3.3「發布觀測／回傳邊界」列）。先記事件，再保全來源、釋放與清理（§2.1 第 1 項）。
        _record_interrupt(state, exc, "runner.run_side_call", round_number, label)
        _emit_exception(state, "runner.run_side_call", exc, round=round_number, side=label,
                        general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
                        reason_use="round_abort", side_progress=progress)
    finally:
        try:
            # 身分已驗證側別的來源在釋放前保全；主體被 T6 例外打斷時也補做一次純讀取。
            collect_findings_once()
        except BaseException as exc:  # noqa: BLE001 - 保全段的例外入冊後仍釋放與清理
            _record_interrupt(state, exc, "side.collect_findings_projection", round_number, label)
            _emit_exception(state, "side.collect_findings_projection", exc, round=round_number, side=label,
                            general_reason="HARNESS_COMPARATOR_ERROR", general_stop="none",
                            reason_use="round_abort" if not isinstance(exc, Exception) else "run_only",
                            side_progress=progress)
        try:
            finish_owned()
        except BaseException as exc:  # noqa: BLE001 - 收尾中斷入冊；共同出口依旗標補做
            _record_interrupt(state, exc, "side.finish_owned", round_number, label)
            _emit_exception(
                state, "side.finish_owned", exc, round=round_number, side=label,
                general_reason="HARNESS_SUITE_INFRA_ERROR", general_stop="block_sides",
                reason_use="round_abort", side_progress=progress,
            )

    if state.journal.stop_run or not started_ok:
        progress.finished_at = progress.started_at
    else:
        finished_ok, finished = dependency(
            "side.finished_at", "finished_at", _timestamp, now,
            reason="HARNESS_SUITE_INFRA_ERROR", stop="block_sides",
        )
        progress.finished_at = finished if finished_ok else progress.started_at
    return progress.result()


def _collect_findings(state: _RunState, progress: _SideProgress, required_case_ids: set[str], out_dir: Path) -> None:
    report_ref = _report_ref(progress.report_dir, out_dir, f"r{progress.round}-{progress.label}/report")
    found = None
    for attempt in (1, 2):
        with _event_scope(progress.round, progress.label, "side.collect_findings", attempt):
            try:
                # 可信來源先保存，入冊若被打斷，持有期修補可由此補上 FAIL，不重跑外部呼叫（R11-01）。
                # 報告位置在呼叫前先記下；依賴結果與 progress.found 同敘述保存（R12-04）。
                progress.findings_report_ref = report_ref
                if progress.layer in _HARDWARE_LAYERS:
                    progress.found = found = l23_compare.collect_side_findings(
                        progress.report_dir, layer=progress.layer, side=progress.label.lower(),
                        suite_status=_suite_status(progress.suite), required_case_ids=required_case_ids,
                        round=progress.round, report_ref=report_ref,
                    )
                else:
                    progress.found = found = ab_diff.collect_side_findings(
                        progress.report_dir, side=progress.label.lower(), required_case_ids=required_case_ids,
                        round=progress.round, report_ref=report_ref,
                    )
            except BaseException as exc:
                _record_interrupt(state, exc, "side.collect_findings", progress.round, progress.label, attempt)
                non_general = not isinstance(exc, Exception)
                reason = ("HARNESS_ABORTED" if isinstance(exc, KeyboardInterrupt) else
                          "HARNESS_SUITE_INFRA_ERROR" if non_general else "HARNESS_COMPARATOR_ERROR")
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
    _register_side_findings(state, progress, found, report_ref)


def _register_side_findings(
    state: _RunState, progress: _SideProgress, found: Mapping[str, Any], report_ref: str,
    *, backfill: bool = False,
) -> None:
    """把單側收集的結果登記進 journal 與報告清單；可重入（同一來源不重複入冊），供修補重做。

    ``backfill`` 由補登呼叫端傳入；補登與正常路徑同樣先檢查身分是否已驗證，未驗證的來源不補登成 FAIL。

    身分未通過時依 s3.md 2026-12-22 的登記規則表分流（判斷只在 ``suites.partition_side_findings``）：只有單案級違規時，
    其他案的來源照已核實處理；整側級違規或核對沒完成時，全部列未核實。這裡只決定來源登記到哪裡，不改變
    ``identity_verified``、INFRA 事件與停止後續側別。"""
    trusted = found
    if not progress.identity_verified:
        trusted, withheld_rows, withheld_tokens = suites.partition_side_findings(
            progress.label, progress.case_ids, progress.identity_violations, found,
        )
        for row in withheld_rows:
            _append_finding(state.unverified_failures, row)
        # 設計 §3.3／§3.6：身分未驗證時，parser 回傳的安全來源只作未驗證診斷保留，
        # 不升格為已核實的 safety FAIL（I7），也不得丟棄（R10-05）。
        for token, why in withheld_tokens:
            _append_unverified_safety(state.unverified_failures, token, side_label=progress.label,
                                      round_number=progress.round, report_ref=report_ref, why=why)
    for row in trusted["failures"]:
        if progress.label == "B":
            # 結構規則二：先入冊 FAIL 事件，再登記來源列。
            _register_product_failure(state, row, point="side.collect_findings", round=progress.round,
                                      side=progress.label, backfill=backfill)
        else:
            # A 單側 FAIL 是 baseline，不產生產品 FAIL 候選。
            _append_finding(state.baseline_failures, row)
    for row in trusted["unverified_failures"]:
        _append_finding(state.unverified_failures, row)
    for token in trusted["safety_violations"]:
        _register_safety_finding(state, token, report_ref=report_ref, point="side.collect_findings",
                                 round=progress.round, side=progress.label, backfill=backfill)
    progress.findings_collected = progress.identity_verified
    progress.findings_registered = True


def _append_unverified_safety(
    target: list[dict[str, Any]],
    token: Any,
    *,
    side_label: str,
    round_number: int,
    report_ref: str,
    why: str,
) -> bool:
    """以明確的未驗證狀態保留安全來源（token、輪、側、報告位置），以 token＋輪＋位置去重。"""
    if not isinstance(token, str) or not token:
        return False
    parts = token.split(":", 2)
    row = {
        "side": side_label.lower(),
        "case": parts[1] if len(parts) == 3 else None,
        "invariant": parts[2] if len(parts) == 3 else None,
        "token": token,
        "kind": "safety_violation",
        "status": "unverified",
        "reason": "invariant FAIL from side without completed identity verification",
        "round": round_number,
        "report_ref": report_ref,
        "unverified_reason": why,
    }
    key = (token, round_number, report_ref)
    if any((item.get("token"), item.get("round"), item.get("report_ref")) == key for item in target):
        return False
    target.append(row)
    return True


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
            "report_ref": f"r{round_number}-{_ROW_SIDE_LABELS[side]}/report",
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


def _append_finding(target: list[dict[str, Any]], row: dict[str, Any]) -> bool:
    key = (row.get("side"), row.get("case"), row.get("source_ref"), row.get("round"))
    if not any(
        (item.get("side"), item.get("case"), item.get("source_ref"), item.get("round")) == key
        for item in target
    ):
        target.append(dict(row))
        return True
    return False


def _build_report(
    manifest: AbManifest,
    trees: dict[str, dict[str, str]],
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
    harness_identity: dict[str, Any],
    notes: list[str],
    events: list[dict[str, Any]],
    decision: dict[str, Any],
    bench_lock: dict[str, Any] | None = None,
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
    host_name: str = socket.gethostname()
    report_notes = _unique(notes)
    # 裁決 2026-12-23：L3 涵蓋核對略過的不變量要寫進 notes，不得無聲略過。清單隨 manifest 載入時凍結，
    # 這裡只做投影（不是事件期間的寫入，每次報告嘗試重算的結果相同）。
    skips = manifest.longrun_coverage_skips
    coverage_notes = (
        ["longrun coverage skip list unavailable"] if skips is None
        else [f"invariant only referenced by excluded longrun cases: {name}" for name in skips]
    )
    dut_com_pair = _jsonable(manifest.dut.com_pair)
    host_platform = platform.platform()
    host_machine = platform.machine()
    side_rows = []
    for side in side_results:
        side_tree = trees.get(side.label, {})
        side_row = _side_report(manifest, side, side_tree)
        side_rows.append(side_row)
    round_rows = []
    for item in rounds:
        round_row = _round_report(item)
        round_rows.append(round_row)
    # 硬體層才有的頂層欄位（RN-4）；L1.5 的報告鍵不變。
    layer_fields: dict[str, Any] = {"bench_lock": bench_lock} if manifest.layer in _HARDWARE_LAYERS else {}
    return {
        **layer_fields,
        "schema_version": 2,
        "events": events,
        "decision": dict(decision),
        "ab_manifest_sha256": manifest.source_sha256,
        "run_id": manifest.run_id,
        "layer": manifest.layer,
        "platform": manifest.platform,
        # EL-6（Stage 3 機制設計 r4）：本段的出口與宣告的執行地點（缺值即 EL-1），供後續的出口組合核對（讀段報告由 T14B 負責）。
        "exit_item_id": manifest.exit_item_id,
        "execution_location": manifest.execution_location,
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
            "com_pair": dut_com_pair,
            "image": manifest.dut.image,
            "image_digest": manifest.dut.image_digest,
            "boards": list(manifest.dut.boards),
        },
        "authorization": _authorization_report(manifest),
        "endpoint": manifest.endpoint,
        "host": {
            "platform": host_platform,
            "machine": host_machine,
            "hostname_sha256_16": hashlib.sha256(host_name.encode("utf-8")).hexdigest()[:16],
        },
        "harness_identity": dict(harness_identity),
        "not_before": not_before,
        "sides": side_rows,
        "rounds": round_rows,
        "product_failures": product_failures,
        "baseline_failures": baseline_failures,
        "unverified_failures": unverified_failures,
        "safety_violations": safety_violations,
        "safety_findings": safety_findings,
        "verdict": verdict,
        "reason_code": reason_code,
        "started_at": started_at,
        "finished_at": finished_at,
        "notes": [*report_notes, *coverage_notes],
    }


def _side_report(manifest: AbManifest, result: SideResult, trees: dict[str, str]) -> dict[str, Any]:
    side = _side(manifest, result.label)
    manifest_doc: dict[str, Any] = dict(side.manifest_doc)
    runtime_digest = ab_manifest.runtime_digest(side.manifest_doc)
    cli_exe = os.path.realpath(str(side.cli_exe))
    cli_sha256 = _file_digest(side.cli_exe)
    daemon_exe = os.path.realpath(str(side.daemon_exe))
    daemon_sha256 = _file_digest(side.daemon_exe)
    suite_doc = None
    daemon_status_version = None
    if result.suite is not None:
        suite_doc = {
            "status": result.suite.status,
            "rc": result.suite.rc,
            "identity": _jsonable(result.suite.identity),
        }
        if result.hardware is not None:
            suite_identity = dict(result.suite.identity)
            daemon_status_version = suite_identity.get("daemon_status_version")
    release_doc = _release_report(result.release)
    if release_doc is not None and result.release_error is not None:
        release_doc["error"] = result.release_error
    # L1.5 只做實例新鮮度自檢；硬體層是真的核對過板子，另有起停與清點欄位（RN-4）。
    if result.hardware is None:
        layer_fields: dict[str, Any] = {"instance_fresh_violations": list(result.clean_violations)}
    else:
        layer_fields = _hardware_report(result.hardware)
        layer_fields["dut_clean_violations"] = list(result.clean_violations)
    return {
        **layer_fields,
        "label": result.label,
        "role": result.role,
        "round": result.round,
        "status": (result.suite.status if result.suite is not None
                   else "aborted" if result.abort_code is not None else "not_run"),
        "release_manifest_sha256": side.release_manifest.sha256,
        "runtime_digest": runtime_digest,
        "bundle_tree_sha256": trees.get("bundle_tree_sha256"),
        "runtime_tree_sha256": trees.get("runtime_tree_sha256"),
        "cli_exe": cli_exe,
        "cli_sha256": cli_sha256,
        "daemon_exe": daemon_exe,
        "daemon_sha256": daemon_sha256,
        "bundle_version": manifest_doc.get("bundle_version"),
        # EL-6：各段候選必須相同（B 候選 commit），組合器以此核對並綁定同一候選的 L1 結果。
        "git_revision": manifest_doc.get("git_revision"),
        "daemon_status_version": daemon_status_version,
        "suite": suite_doc,
        "identity_violations": list(result.identity_violations),
        "identity_verified": result.identity_verified,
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
        if side.hardware is not None and side.suite is None:
            # 硬體層的停止前快照直接問 daemon，不讀端點檔；沒跑 suite 就不會有這個檔，也不可能判 PASS。
            continue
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
    required_index = 0
    for path in required_paths:
        required_index += 1
        try:
            relative = Path(path).relative_to(out_dir).as_posix()
            if not relative or relative == "." or relative.startswith("../"):
                raise ValueError("required output path is not a file beneath out_dir")
            required.add(relative)
        except (TypeError, ValueError):
            inventory_error = True
            # 報告端以文字去重（_unique）：不同必要路徑的同一類錯誤要帶各自的來源（序號），不得併成一則。
            notes.append(f"required output file is outside out_dir or has an invalid path: #{required_index}")

    def onerror(exc: OSError) -> None:
        nonlocal inventory_error
        inventory_error = True
        # 同上：不同目錄的走訪錯誤帶各自的目錄，與整個走訪失敗（下方）的文字不同。
        failed_dir = exc.filename if isinstance(getattr(exc, "filename", None), (str, os.PathLike)) else None
        failed_text = _relative_text(Path(failed_dir), out_dir) if failed_dir is not None else "unknown directory"
        notes.append(f"output file inventory incomplete: {_safe_type_name(exc)}: {failed_text}")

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
                        notes.append(f"output symlink or non-directory omitted: {_relative_text(path, out_dir)}")
                except OSError:
                    inventory_error = True
                    notes.append(f"output directory unavailable: {_relative_text(path, out_dir)}")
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
                        notes.append(f"output symlink or non-regular file omitted: {_relative_text(path, out_dir)}")
                        continue
                    resolved = path.resolve(strict=True)
                    resolved.relative_to(out_dir)
                    digest = jsonio.sha256_file(path)
                    if not isinstance(digest, str) or re.fullmatch(r"[0-9a-f]{64}", digest) is None:
                        raise ValueError("invalid SHA-256 result")
                except Exception:  # noqa: BLE001 - 附件雜湊與路徑檢查皆 fail closed
                    inventory_error = True
                    notes.append(f"output file could not be inventoried: {_relative_text(path, out_dir)}")
                    continue
                files.append({"path": path.relative_to(out_dir).as_posix(), "sha256": digest})
    except Exception as exc:  # noqa: BLE001 - 列冊遍歷不完整不得判 PASS
        inventory_error = True
        notes.append(f"output file inventory incomplete: {_safe_type_name(exc)}")

    listed = {item["path"] for item in files}
    for relative in sorted(required - listed):
        inventory_error = True
        notes.append(f"required output file unavailable: {relative}")
    return sorted(files, key=lambda item: item["path"]), inventory_error


def _relative_text(path: Path, out_dir: Path) -> str:
    """列冊診斷用的相對路徑；在 except 區塊內呼叫，因此本身不得拋錯。"""
    try:
        return Path(path).relative_to(out_dir).as_posix()
    except Exception:  # noqa: BLE001 - 診斷文字不得再拋錯
        return "<path outside out_dir>"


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
    data = source.read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    if digest != frozen.sha256:
        notes.append("candidate context changed after manifest load")
        return {"sha256": frozen.sha256, "context": _jsonable(document)}
    with target.open("xb") as stream:
        stream.write(data)
    return {"sha256": frozen.sha256, "context": _jsonable(document)}


def _copy_and_verify_candidate_context(
    manifest: AbManifest,
    out_dir: Path,
    notes: list[str],
) -> tuple[dict[str, Any] | None, bool]:
    """在 context_copy 接點內完成複製與必要檔案查驗，讓兩者共用例外邊界。"""
    context = _copy_candidate_context(manifest, out_dir, notes)
    complete = manifest.candidate_context is None or (out_dir / "stage3-context.json").is_file()
    return context, complete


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


def _hardware_gate_problems(manifest: AbManifest) -> list[str]:
    """GT-1（T6-2 L2／L3 接線設計 §2.2）：只看 manifest，不執行任何命令；有任何一項就不碰硬體。"""
    problems: list[str] = []
    if manifest.platform != "linux":
        problems += [f"hardware layer not delivered on {manifest.platform} (5B-4)"]
    if manifest.execution_location not in {None, "EL-1"}:
        problems += ["hardware layer supports EL-1 only"]
    if manifest.candidate_context is None or manifest.candidate_context_doc is None:
        problems += ["run context unavailable"]
    if not manifest.dut.reset_argv:
        problems += ["dut reset not configured"]
    if not manifest.dut.fingerprint_argv:
        problems += ["dut fingerprint not configured"]
    return problems


def _endpoint_directory_notes(endpoint: str) -> list[str]:
    """endpoint 上層目錄已存在而且別人進得去時留一則說明；不改權限（目錄不是本次建立的）。"""
    parent = os.path.dirname(endpoint)
    if not os.path.isdir(parent):
        return []  # 還沒建立：``side_daemon.activate`` 以 0700 建立，建不成就是起 daemon 失敗
    mode = stat.S_IMODE(os.stat(parent).st_mode)
    if mode & 0o077:
        return [f"endpoint directory already exists with mode {mode:04o}; permissions left unchanged"]
    return []


def _hardware_precheck(manifest: AbManifest) -> tuple[list[str], suites.BenchSettings | None]:
    """GT-2：兩側各查一次靜態條件；全部成立才取出 bench 設定。"""
    problems: list[str] = []
    for side in manifest.sides:
        problems += suites.static_problems(manifest, side)
    if problems:
        return _unique(problems), None
    return [], suites.bench_settings(manifest)


def _bench_lock_report(bench_lock: dict[str, Any]) -> dict[str, Any] | None:
    """報告頂層的 ``bench_lock``；沒走到取鎖時為 None，取不到時只有路徑。"""
    if not bench_lock:
        return None
    return {key: bench_lock.get(key) for key in ("path", "device", "inode", "acquired_at", "released_at")}


def _hardware_report(facts: Mapping[str, Any]) -> dict[str, Any]:
    """RN-4：硬體層每側的報告欄位；只投影 ``_SideProgress.hardware_facts`` 保存的事實。"""
    ownership = facts["ownership"]
    deactivation: dict[str, Any] | None = None
    if facts["deactivate_recorded"]:
        ended = facts["deactivation"]
        waited_s = facts["listener_wait_s"]
        deactivation = {
            "row": ended.row if ended is not None else None,
            "listener": ended.listener if ended is not None else None,
            "listener_pid": ended.listener_pid if ended is not None else None,
            "rc": ended.rc if ended is not None else None,
            "problems": facts["deactivate_problems"],
            "waited": waited_s > 0,
            "waited_s": round(waited_s, 3),
        }
    resources: dict[str, Any] | None = None
    if facts["resources_recorded"]:
        survey = facts["survey"]
        resources = {} if survey is None else survey.document()
        resources["problems"] = facts["resource_problems"]
        # 以清理函式實際回報的為準：確認不了目錄還在時，不宣稱已保留。
        retained = False
        for item in facts["cleanup_returned"] or ():
            if item.startswith("run dir retained: "):
                retained = True
        resources["run_dir_retained"] = retained
        resources["run_dir_retain_reason"] = facts["retain_reason"] or None
    return {
        "dut_clean": facts["dut_clean"],
        "activation": {
            "outcome": facts["activation_outcome"],
            "ownership": asdict(ownership) if ownership is not None else None,
        },
        "deactivation": deactivation,
        "resources": resources,
    }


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


def _identity_report(identity: HarnessIdentity) -> dict[str, Any]:
    return {
        "platform": identity.platform,
        "checked": identity.platform == "posix",
        "euid": identity.euid,
        "cap_eff": identity.cap_eff,
    }


def _project_harness_identity(identity: HarnessIdentity) -> tuple[dict[str, Any], bool]:
    """在受保護的前置接點內完成身分報告與執行閘門投影。"""
    return _identity_report(identity), _harness_is_allowed(identity)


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
    return jsonio.sha256_file(path)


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
        data: bytes = value
        return data.decode("utf-8", errors="replace")
    return str(value)


def _jsonable(value: Any) -> Any:
    if isinstance(value, Path):
        return str(value)
    if isinstance(value, Mapping):
        mapping_copy: dict[Any, Any] = dict(value)
        projected: dict[str, Any] = {}
        for key, item in mapping_copy.items():
            projected[str(key)] = _jsonable(item)
        return projected
    if isinstance(value, (tuple, list)):
        converted: list[Any] = []
        for item in value:
            converted += [_jsonable(item)]
        return converted
    if hasattr(value, "__dataclass_fields__"):
        data = asdict(value)
        return _jsonable(data)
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
