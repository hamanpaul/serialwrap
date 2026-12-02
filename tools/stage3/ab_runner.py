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
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Callable, Mapping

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


class _NonGeneralEvents(Exception):
    """把收集重試中所有非一般例外按發生順序交回側別收尾。"""

    def __init__(self, events: tuple[BaseException, ...]) -> None:
        self.events = events
        super().__init__("非一般例外已記錄")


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
    """依凍結 manifest 順序執行 L1.5 A/B，並在所有可寫路徑產生報告。

    T6-1 對 L2／L3 在任何 harness 命令前 fail closed；長跑帳本與檢查點完全
    不載入、不讀取。`load_manifest` 失敗、輸出目錄已存在或位於 checkout 內時
    直接拒絕，因為這些情況沒有安全的新報告位置。
    """
    root = Path(repo_root).resolve()
    manifest = ab_manifest.load_manifest(
        Path(manifest_path), repo_root=root, trusted_pair_map=trusted_pair_map,
    )

    requested_output = Path(out_dir)
    output = requested_output.resolve()
    if os.path.lexists(str(requested_output)):
        raise HarnessError("HARNESS_MANIFEST_INVALID", "輸出目錄已存在")
    if output == root or root in output.parents:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "輸出目錄必須位於 repo_root 之外")
    try:
        output.mkdir(mode=0o700, parents=True, exist_ok=False)
        if os.name == "posix":
            output.chmod(0o700)
    except FileExistsError as exc:
        raise HarnessError("HARNESS_MANIFEST_INVALID", "輸出目錄已存在") from exc
    except OSError as exc:
        raise HarnessError("HARNESS_MANIFEST_INVALID", f"無法建立輸出目錄：{type(exc).__name__}") from exc

    report_path = output / "ab-report.json"
    started_at = ""
    base_env: dict[str, str] = {}
    initial_reason: str | None = None
    initial_notes: list[str] = []
    tool_revision: str | None = None
    not_before: int | None = None
    identity_doc: dict[str, Any] = {"platform": None, "checked": False, "euid": None, "cap_eff": None}
    trees: dict[str, dict[str, str]] = {}
    side_results: list[SideResult] = []
    round_results: list[RoundResult] = []
    product_failures: list[dict[str, Any]] = []
    baseline_failures: list[dict[str, Any]] = []
    unverified_failures: list[dict[str, Any]] = []
    safety_violations: list[str] = []
    safety_findings: list[dict[str, Any]] = []
    non_general_exceptions: list[BaseException] = []
    active_round: tuple[int, tuple[str, str], list[SideResult]] | None = None
    stage3_context: dict[str, Any] | None = None
    candidate_results: list[tuple[str, str | None]] = []

    def record_non_general_exception(exc: BaseException) -> None:
        non_general_exceptions.append(exc)
        candidate_results.append(_exception_candidate(exc))

    try:
        # 輸出目錄建立後的所有執行步驟都落到下方唯一的報告收尾出口。
        started_at = _timestamp(now)
        base_env = dict(os.environ)
        stage3_context = _copy_candidate_context(manifest, output, initial_notes)
        if manifest.candidate_context is not None and not (output / "stage3-context.json").is_file():
            initial_reason = "HARNESS_MANIFEST_DRIFT"
            initial_notes.append("candidate context copy is unavailable")
            candidate_results.append(("INFRA_ERROR", "HARNESS_MANIFEST_DRIFT"))

        # T6-1 層別防線刻意放在身分、boot clock、Git 與 suite 檢查之前。
        if manifest.layer in {"l2", "l3"}:
            initial_reason = "HARNESS_SUITE_INFRA_ERROR"
            initial_notes.append(f"layer {manifest.layer} runner not delivered (5B-3)")
        else:
            identity = _safe_harness_identity()
            identity_doc = _identity_report(identity)
            if not _harness_is_allowed(identity):
                initial_reason = "HARNESS_RELEASE_UNCONFIRMED"
                initial_notes.append("harness identity is root, privileged, or unavailable")
            else:
                # 兩側共用同一個 boot-relative 邊界，並在任何側程序啟動前取得。
                try:
                    not_before = release_check.boot_ticks_now()
                except Exception as exc:  # noqa: BLE001 - 時鐘依賴違約時，無法確認釋放界線便停止執行
                    not_before = None
                    initial_notes.append(f"boot ticks unavailable: {type(exc).__name__}")
                    initial_reason = "HARNESS_RELEASE_UNCONFIRMED"
                    candidate_results.append(("INFRA_ERROR", "HARNESS_RELEASE_UNCONFIRMED"))

                tool_revision = _tool_revision(run, root)
                if tool_revision is None:
                    initial_notes.append("tool revision unavailable")
                try:
                    violations = ab_manifest.verify_frozen(
                        manifest,
                        repo_root=root,
                        run=run,
                        tool_revision=tool_revision,
                        trusted_pair_map=trusted_pair_map,
                    )
                except HarnessError as exc:
                    violations = [exc.detail or str(exc)]
                except Exception as exc:  # noqa: BLE001 - 凍結輸入驗證必須 fail closed
                    violations = [f"verify_frozen failed: {type(exc).__name__}: {exc}"]
                if violations:
                    initial_reason = _initial_reason(violations[0])
                    initial_notes.extend(_text(value) for value in violations)
                else:
                    for side in manifest.sides:
                        try:
                            trees[side.label] = {
                                "bundle_tree_sha256": ab_manifest.bundle_tree_sha256(side.bundle_dir),
                                "runtime_tree_sha256": ab_manifest.runtime_tree_sha256(side.bundle_dir),
                            }
                        except Exception as exc:  # noqa: BLE001 - 非一般檔與讀取錯誤皆視為漂移
                            initial_reason = "HARNESS_MANIFEST_DRIFT"
                            initial_notes.append(f"{side.label}: bundle tree unavailable: {type(exc).__name__}: {exc}")
                            break

                if initial_reason is None:
                    initial_notes.append("daemon_status_version not observed by bridge runner")
                    selected_probe = probe if probe is not None else release_check.default_probe()
                    orders = [("A", "B")]
                    if manifest.reverify.enabled:
                        orders.append(("B", "A"))
                    stop_all = False
                    for round_number, order in enumerate(orders, start=1):
                        this_round: list[SideResult] = []
                        active_round = (round_number, order, this_round)
                        round_abort: str | None = None
                        interrupted_in_round: KeyboardInterrupt | None = None
                        recorded_sides: dict[tuple[str, int], int] = {}
                        collected_sides: set[tuple[str, int]] = set()

                        def record_side_result(side_result: SideResult, *, collect: bool) -> None:
                            key = (side_result.label, side_result.round)
                            position = recorded_sides.get(key)
                            if position is None:
                                position = len(side_results)
                                recorded_sides[key] = position
                                side_results.append(side_result)
                                this_round.append(side_result)
                            else:
                                side_results[position] = side_result
                                for index, existing in enumerate(this_round):
                                    if (existing.label, existing.round) == key:
                                        this_round[index] = side_result
                                        break
                            if collect and key not in collected_sides:
                                # 先標記，避免收集本身中斷後在 finally 重複記錄來源。
                                collected_sides.add(key)
                                _collect_findings(
                                    side_result,
                                    set(manifest.case_ids),
                                    output,
                                    product_failures,
                                    baseline_failures,
                                    unverified_failures,
                                    safety_violations,
                                    safety_findings,
                                    initial_notes,
                                    candidate_results,
                                )

                        for label in order:
                            side_result, side_exception = _run_side(
                                manifest,
                                label,
                                round_number,
                                output,
                                root,
                                trees,
                                base_env=base_env,
                                required_case_ids=set(manifest.case_ids),
                                run=run,
                                spawn=spawn,
                                probe=selected_probe,
                                clock=clock,
                                sleep=sleep,
                                now=now,
                                not_before=not_before,
                                tool_revision=tool_revision,
                                trusted_pair_map=trusted_pair_map,
                                record_side=record_side_result,
                                exception_events=non_general_exceptions,
                                candidate_results=candidate_results,
                            )
                            record_side_result(side_result, collect=True)
                            if side_exception is not None:
                                interrupted_in_round = side_exception
                            if side_result.abort_code is not None:
                                round_abort = side_result.abort_code
                                break

                        if round_abort is not None:
                            product_failed = _has_product_failure(product_failures, baseline_failures,
                                                                  safety_findings, round_number)
                            if product_failed:
                                verdict = "FAIL"
                                round_notes = ["aborted after product failure"]
                            elif round_abort == "HARNESS_ABORTED":
                                verdict = "ABORTED"
                                round_notes = ["執行期間收到 KeyboardInterrupt"]
                            else:
                                verdict = "INFRA_ERROR"
                                round_notes = []
                            round_notes.extend(
                                f"{item.label}: aborted with {item.abort_code}"
                                for item in this_round if item.abort_code
                            )
                            round_notes.extend(note for item in this_round for note in item.notes)
                            round_results.append(RoundResult(
                                round_number, order, None, verdict, round_abort, tuple(_unique(round_notes)),
                            ))
                            active_round = None
                            stop_all = True
                            break

                        try:
                            required_case_ids, cases = ab_manifest.required_cases(manifest, repo_root=root)
                            changes_path = _input_path(root, manifest.allowed_differences.path)
                            registered = ab_verdict.load_registered_changes(changes_path)
                            case_change_map = ab_verdict.case_changes(changes_path)
                            a_side = next(item for item in this_round if item.label == "A")
                            b_side = next(item for item in this_round if item.label == "B")
                            diff = ab_diff.diff_l15(
                                a_side.report_dir,
                                b_side.report_dir,
                                registered=registered,
                                case_changes=case_change_map,
                                required_case_ids=required_case_ids,
                                rules_path=root / "contracts" / "ab_normalization.yaml",
                            )
                            _collect_diff_product_failures(
                                manifest.layer, diff, registered, round_number, product_failures,
                            )
                            verdict, reason_code, notes = ab_verdict.combine(
                                manifest.layer,
                                a_status=_suite_status(a_side.suite),
                                b_status=_suite_status(b_side.suite),
                                diff=diff,
                                registered=registered,
                            )
                            round_results.append(RoundResult(
                                round_number, order, diff, verdict, reason_code,
                                tuple(_unique([*notes, *(note for side in this_round for note in side.notes)])),
                            ))
                            active_round = None
                        except KeyboardInterrupt as exc:
                            record_non_general_exception(exc)
                            product_failed = _has_product_failure(product_failures, baseline_failures,
                                                                  safety_findings, round_number)
                            notes = ["比較階段收到 KeyboardInterrupt"]
                            if product_failed:
                                notes.append("comparison interrupted after product failure")
                            round_notes = _unique([
                                *notes,
                                *(note for side in this_round for note in side.notes),
                            ])
                            round_results.append(RoundResult(
                                round_number, order, None,
                                "FAIL" if product_failed else "ABORTED",
                                "HARNESS_ABORTED", tuple(round_notes),
                            ))
                            active_round = None
                            stop_all = True
                        except HarnessError as exc:
                            product_failed = _has_product_failure(product_failures, baseline_failures,
                                                                  safety_findings, round_number)
                            notes = [exc.detail or str(exc)]
                            if product_failed:
                                notes.append("comparison failed after product failure")
                            round_results.append(RoundResult(
                                round_number, order, None,
                                "FAIL" if product_failed else "INFRA_ERROR",
                                "HARNESS_COMPARATOR_ERROR", tuple(_unique(notes)),
                            ))
                            active_round = None
                        except Exception as exc:  # noqa: BLE001 - 比較錯誤不得抹除已保全 FAIL
                            product_failed = _has_product_failure(product_failures, baseline_failures,
                                                                  safety_findings, round_number)
                            notes = [f"comparator failed: {type(exc).__name__}: {exc}"]
                            if product_failed:
                                notes.append("comparison failed after product failure")
                            round_results.append(RoundResult(
                                round_number, order, None,
                                "FAIL" if product_failed else "INFRA_ERROR",
                                "HARNESS_COMPARATOR_ERROR", tuple(_unique(notes)),
                            ))
                            active_round = None
                        if interrupted_in_round is not None:
                            stop_all = True
                            break
                        if stop_all:
                            break
    except KeyboardInterrupt as exc:
        record_non_general_exception(exc)
        if active_round is not None:
            round_number, order, this_round = active_round
            product_failed = _has_product_failure(product_failures, baseline_failures,
                                                  safety_findings, round_number)
            round_results.append(RoundResult(
                round_number,
                order,
                None,
                "FAIL" if product_failed else "ABORTED",
                "HARNESS_ABORTED",
                tuple(_unique([
                    "執行期間收到 KeyboardInterrupt",
                    *(["中斷前已有已核實產品或安全 FAIL"] if product_failed else []),
                    *(note for side in this_round for note in side.notes),
                ])),
            ))
            active_round = None
        elif not any(item.verdict == "FAIL" for item in round_results):
            round_results.append(RoundResult(
                len(round_results) + 1, ("A", "B"), None, "ABORTED", "HARNESS_ABORTED",
                ("執行期間收到 KeyboardInterrupt",),
            ))
    except HarnessError as exc:
        initial_reason = exc.code
        initial_notes.append(exc.detail or str(exc))
        if active_round is not None:
            round_number, order, this_round = active_round
            product_failed = _has_product_failure(product_failures, baseline_failures,
                                                  safety_findings, round_number)
            round_results.append(RoundResult(
                round_number, order, None,
                "FAIL" if product_failed else "INFRA_ERROR",
                exc.code,
                tuple(_unique([exc.detail or str(exc), *(note for side in this_round for note in side.notes)])),
            ))
            active_round = None
    except Exception as exc:  # noqa: BLE001 - 未預期 harness 錯誤仍須留下報告
        initial_reason = "HARNESS_SUITE_INFRA_ERROR"
        initial_notes.append(f"A/B 執行器錯誤：{type(exc).__name__}: {exc}")
        candidate_results.append(("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"))
        if active_round is not None:
            round_number, order, this_round = active_round
            product_failed = _has_product_failure(product_failures, baseline_failures,
                                                  safety_findings, round_number)
            round_results.append(RoundResult(
                round_number, order, None,
                "FAIL" if product_failed else "INFRA_ERROR",
                "HARNESS_SUITE_INFRA_ERROR",
                tuple(_unique([
                    f"A/B 執行器錯誤：{type(exc).__name__}: {exc}",
                    *(note for side in this_round for note in side.notes),
                ])),
            ))
            active_round = None
    except BaseException as exc:  # noqa: BLE001 - 系統級中斷也先走報告收尾再重拋
        record_non_general_exception(exc)
        initial_reason = "HARNESS_SUITE_INFRA_ERROR"
        initial_notes.append(f"A/B 執行器非一般例外：{type(exc).__name__}: {exc}")
        if active_round is not None:
            round_number, order, this_round = active_round
            product_failed = _has_product_failure(
                product_failures, baseline_failures, safety_findings, round_number,
            )
            round_results.append(RoundResult(
                round_number,
                order,
                None,
                "FAIL" if product_failed else "INFRA_ERROR",
                "HARNESS_SUITE_INFRA_ERROR",
                tuple(_unique([
                    f"A/B 執行器非一般例外：{type(exc).__name__}: {exc}",
                    *(note for side in this_round for note in side.notes),
                ])),
            ))
            active_round = None

    # 唯一收尾出口：列冊、合併結果、組裝報告與寫入都在此處處理。
    report_notes = _unique(initial_notes)
    files: list[dict[str, str]] = []
    inventory_error = False
    try:
        files, inventory_error = _output_files(
            output,
            report_notes,
            required_paths=_required_output_paths(manifest, side_results, output),
        )
    except BaseException as exc:  # noqa: BLE001 - 收尾中斷也要留下可診斷報告
        inventory_error = True
        report_notes.append(f"附件列冊未完成：{type(exc).__name__}: {exc}")
        if isinstance(exc, Exception):
            report_notes.append("附件列冊例外已轉為 HARNESS_SUITE_INFRA_ERROR")
        else:
            record_non_general_exception(exc)
    if inventory_error and not any("附件列冊未完成" in note for note in report_notes):
        report_notes.append("附件列冊未完成：至少一項原始證據無法完整確認")
    if inventory_error:
        candidate_results.append(("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"))

    def merge_known_candidates() -> tuple[str, str | None]:
        if round_results:
            merged = (round_results[0].verdict, round_results[0].reason_code)
            for round_result in round_results[1:]:
                merged = _merge_verdict_results(
                    merged, (round_result.verdict, round_result.reason_code),
                )
            if initial_reason is not None:
                merged = _merge_verdict_results(merged, ("INFRA_ERROR", initial_reason))
        else:
            merged = ("INFRA_ERROR", initial_reason)
        if product_failures or safety_findings:
            merged = _merge_verdict_results(merged, ("FAIL", merged[1]))
        for candidate in candidate_results:
            merged = _merge_verdict_results(merged, candidate)
        if merged[0] == "INFRA_ERROR" and merged[1] is None:
            merged = ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR")
        return merged

    try:
        verdict, reason_code = _final_result(round_results, "INFRA_ERROR", initial_reason)
        if product_failures or safety_findings:
            verdict, reason_code = _merge_verdict_results(
                (verdict, reason_code), ("FAIL", reason_code),
            )
        for candidate in candidate_results:
            verdict, reason_code = _merge_verdict_results((verdict, reason_code), candidate)
        if verdict == "INFRA_ERROR" and reason_code is None:
            reason_code = "HARNESS_SUITE_INFRA_ERROR"
        result = AbRunResult(
            verdict=verdict,
            reason_code=reason_code,
            manifest_sha256=manifest.source_sha256,
            sides=tuple(side_results),
            rounds=tuple(round_results),
            report_path=report_path,
        )
    except BaseException as exc:  # noqa: BLE001 - 結果合併失敗也必須保留候選並走報告出口
        report_notes.append(f"結果合併或 AbRunResult 建立失敗：{type(exc).__name__}: {exc}")
        if isinstance(exc, Exception):
            candidate_results.append(("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"))
        else:
            record_non_general_exception(exc)
        verdict, reason_code = merge_known_candidates()
        result = AbRunResult(
            verdict=verdict,
            reason_code=reason_code,
            manifest_sha256=manifest.source_sha256,
            sides=tuple(side_results),
            rounds=tuple(round_results),
            report_path=report_path,
        )

    report_notes.append("報告組裝與原子寫入最多嘗試兩次；第二次失敗後不再重試。")
    finished_at: str | None = None
    report_written = False
    report_error: BaseException | None = None
    for attempt in range(2):
        try:
            if finished_at is None:
                finished_at = _timestamp(now)
            report = _build_report(
                manifest,
                trees,
                stage3_context,
                side_results,
                round_results,
                product_failures=product_failures,
                baseline_failures=baseline_failures,
                unverified_failures=unverified_failures,
                safety_violations=safety_violations,
                safety_findings=safety_findings,
                files=files,
                verdict=verdict,
                reason_code=reason_code,
                started_at=started_at,
                finished_at=finished_at,
                tool_revision=tool_revision,
                not_before=not_before,
                harness_identity=identity_doc,
                notes=report_notes,
            )
            jsonio.atomic_write_text(report_path, jsonio.dumps_report(report))
            result = AbRunResult(
                verdict=verdict,
                reason_code=reason_code,
                manifest_sha256=manifest.source_sha256,
                sides=tuple(side_results),
                rounds=tuple(round_results),
                report_path=report_path,
            )
        except BaseException as exc:  # noqa: BLE001 - 中斷時重試一次後保留原始例外
            detail = f"ab-report.json 收尾第 {attempt + 1} 次失敗：{type(exc).__name__}: {exc}"
            report_error = exc
            if isinstance(exc, Exception):
                candidate_results.append(("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"))
            else:
                record_non_general_exception(exc)
            if not isinstance(exc, Exception):
                priority_exception = non_general_exceptions[0]
                _append_exception_detail(priority_exception, detail)

                if attempt == 0:
                    verdict, reason_code = _merge_verdict_results(
                        (verdict, reason_code), _exception_candidate(exc),
                    )
                    report_notes.append(f"{detail}；已使用相同結果重試報告收尾。")
                    continue

                retry_detail = "報告收尾第二次仍失敗，已停止重試。"
                report_notes.append(retry_detail)
                if priority_exception is not None:
                    _append_exception_detail(priority_exception, retry_detail)
                break

            if attempt == 0:
                # 報告組裝、序列化或寫入的任何一般例外都成為 INFRA 候選並重試一次。
                verdict, reason_code = _merge_verdict_results(
                    (verdict, reason_code), ("INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"),
                )
                report_notes.append(f"{detail}；已轉為 INFRA_ERROR 並重試報告收尾。")
                continue

            report_notes.append(detail)
            if attempt == 1:
                report_notes.append("報告收尾第二次仍失敗，已停止重試。")
                priority_exception = non_general_exceptions[0] if non_general_exceptions else None
            if priority_exception is not None:
                _append_exception_detail(priority_exception, detail)
            break
        else:
            report_written = True
            break

    if not report_written:
        assert report_error is not None
        detail = f"ab-report.json 收尾失敗：{type(report_error).__name__}: {report_error}"
        priority_exception = non_general_exceptions[0] if non_general_exceptions else None
        if priority_exception is not None:
            _append_exception_detail(priority_exception, detail)
            raise priority_exception
        execution_details = "; ".join(report_notes)
        if execution_details:
            detail = f"{detail}；執行診斷：{execution_details}"
        raise RuntimeError(detail) from report_error

    if non_general_exceptions:
        first_exception = non_general_exceptions[0]
        _append_exception_detail(first_exception, "ab-report.json 已完成收尾；保留最先發生的原始例外物件重新拋出。")
        raise first_exception
    return result


def _run_side(
    manifest: AbManifest,
    label: str,
    round_number: int,
    out_dir: Path,
    repo_root: Path,
    trees: Mapping[str, Mapping[str, str]],
    *,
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
    record_side: Callable[..., None],
    exception_events: list[BaseException],
    candidate_results: list[tuple[str, str | None]],
) -> tuple[SideResult, BaseException | None]:
    exception_start = len(exception_events)
    side = _side(manifest, label)
    started_at = ""
    report_dir = out_dir / f"r{round_number}-{label}" / "report"
    suite_run: SuiteRun | None = None
    identity_violations: list[str] = []
    identity_verified = False
    clean_violations: list[str] = []
    cleanup_violations: list[str] = []
    pre_stop: PreStopSnapshot | None = None
    release: ReleaseResult | None = None
    release_error: str | None = None
    notes: list[str] = []
    abort_code: str | None = None
    instance: dut_state.Instance | None = None

    def abort(code: str, note: str | None = None) -> None:
        nonlocal abort_code
        if abort_code is None:
            abort_code = code
        elif abort_code != code:
            notes.append(f"additional abort condition: {code}")
        candidate_results.append(_abort_candidate(code))
        if note:
            notes.append(note)

    def catch_interrupt(exc: KeyboardInterrupt, detail: str) -> None:
        exception_events.append(exc)
        abort("HARNESS_ABORTED", detail)

    def catch_non_general(exc: BaseException, detail: str) -> None:
        if isinstance(exc, KeyboardInterrupt):
            catch_interrupt(exc, detail)
            return
        exception_events.append(exc)
        abort("HARNESS_SUITE_INFRA_ERROR", detail)

    def catch_collected_events(events: _NonGeneralEvents) -> None:
        for exc in events.events:
            detail = f"側別收集重試收到 {type(exc).__name__}: {exc}"
            if isinstance(exc, KeyboardInterrupt):
                catch_interrupt(exc, detail)
            else:
                catch_non_general(exc, detail)

    def side_result(finished_at: str) -> SideResult:
        return SideResult(
            label=label,
            role=side.role,
            round=round_number,
            suite=suite_run,
            identity_violations=tuple(identity_violations),
            identity_verified=identity_verified,
            report_dir=report_dir,
            clean_violations=tuple(clean_violations),
            pre_stop=pre_stop,
            release=release,
            cleanup_violations=tuple(cleanup_violations),
            started_at=started_at,
            finished_at=finished_at,
            abort_code=abort_code,
            notes=tuple(_unique(notes)),
            release_error=release_error,
        )

    try:
        started_at = _timestamp(now)
        try:
            violations = ab_manifest.verify_frozen(
                manifest,
                repo_root=repo_root,
                run=run,
                tool_revision=tool_revision,
                trusted_pair_map=trusted_pair_map,
            )
        except KeyboardInterrupt as exc:
            catch_interrupt(exc, "凍結輸入複驗期間收到 KeyboardInterrupt")
            violations = []
        except Exception as exc:  # noqa: BLE001 - 側間重驗任何錯誤都拒絕執行
            violations = [f"verify_frozen failed: {type(exc).__name__}: {exc}"]
        if violations:
            abort("HARNESS_MANIFEST_DRIFT", "; ".join(_text(item) for item in violations))
        elif abort_code is None:
            try:
                current = {
                    "bundle_tree_sha256": ab_manifest.bundle_tree_sha256(side.bundle_dir),
                    "runtime_tree_sha256": ab_manifest.runtime_tree_sha256(side.bundle_dir),
                }
            except KeyboardInterrupt as exc:
                catch_interrupt(exc, "側別 bundle 指紋檢查期間收到 KeyboardInterrupt")
            except Exception as exc:  # noqa: BLE001 - 非一般檔或讀取錯誤一律視為漂移
                abort("HARNESS_MANIFEST_DRIFT", f"bundle tree unavailable: {type(exc).__name__}: {exc}")
            else:
                if current != trees.get(label):
                    abort("HARNESS_MANIFEST_DRIFT", "bundle tree changed before side")

        if abort_code is None:
            try:
                instance = dut_state.fresh_instance(
                    manifest,
                    side,
                    round=round_number,
                    base_dir=out_dir,
                    base_env=base_env,
                )
                report_dir = instance.report_dir
            except KeyboardInterrupt as exc:
                catch_interrupt(exc, "建立實例期間收到 KeyboardInterrupt")
            except HarnessError as exc:
                abort(exc.code, exc.detail)
            except Exception as exc:  # noqa: BLE001 - 未知實例建立失敗採 fail closed
                abort("HARNESS_DUT_NOT_CLEAN", f"instance setup failed: {type(exc).__name__}: {exc}")

        if instance is not None and abort_code is None:
            try:
                clean_violations = dut_state.verify_clean(
                    manifest,
                    instance,
                    side,
                    run=run,
                    clock=clock,
                    sleep=sleep,
                )
            except KeyboardInterrupt as exc:
                catch_interrupt(exc, "實例新鮮度檢查期間收到 KeyboardInterrupt")
            except HarnessError as exc:
                clean_violations = [exc.detail or str(exc)]
                abort(exc.code, exc.detail)
            except Exception as exc:  # noqa: BLE001 - 無法證明新鮮度即拒絕 suite
                clean_violations = [f"instance freshness check failed: {type(exc).__name__}: {exc}"]
                abort("HARNESS_DUT_NOT_CLEAN", clean_violations[-1])
            if clean_violations and abort_code is None:
                abort("HARNESS_DUT_NOT_CLEAN", "; ".join(clean_violations))

        if instance is not None and abort_code is None:
            try:
                suite_run = suites.run_side(
                    manifest,
                    side,
                    instance,
                    run=run,
                    spawn=spawn,
                    now=now,
                    probe=probe,
                    not_before=not_before,
                    clock=clock,
                )
                notes.extend(suite_run.notes)
            except KeyboardInterrupt as exc:
                catch_interrupt(exc, "suite 執行期間收到 KeyboardInterrupt")
            except HarnessError as exc:
                abort(exc.code, exc.detail)
            except Exception as exc:  # noqa: BLE001 - 例外仍進 finally 釋放路徑
                abort("HARNESS_SUITE_INFRA_ERROR", f"suite execution failed: {type(exc).__name__}: {exc}")

            if suite_run is not None:
                try:
                    identity_violations = suites.verify_run_identity(
                        manifest,
                        side,
                        suite_run,
                        expected_trees=trees[label],
                    )
                    identity_verified = identity_violations == []
                except KeyboardInterrupt as exc:
                    catch_interrupt(exc, "suite artifact 身分驗證期間收到 KeyboardInterrupt")
                except Exception as exc:  # noqa: BLE001 - 無法核實身分不得使用報告
                    identity_violations = [f"run identity verification failed: {type(exc).__name__}: {exc}"]
                if identity_violations:
                    abort("HARNESS_ARTIFACT_MISMATCH", "; ".join(identity_violations))
                elif suite_run.status not in {"PASS", "FAIL", "INFRA_ERROR"}:
                    abort("HARNESS_SUITE_INFRA_ERROR", f"unsupported suite status: {suite_run.status!r}")
                if identity_verified:
                    # 身分一核實就先保全側別來源；後續釋放／清理例外不得抹除已成立 FAIL。
                    record_side(side_result(started_at), collect=True)
    except _NonGeneralEvents as exc:
        catch_collected_events(exc)
    except KeyboardInterrupt as exc:
        catch_interrupt(exc, "側別執行期間收到 KeyboardInterrupt")
    except HarnessError as exc:
        abort(exc.code, exc.detail)
    except Exception as exc:  # noqa: BLE001 - 外層例外也必須進 finally 釋放
        abort("HARNESS_SUITE_INFRA_ERROR", f"side execution failed: {type(exc).__name__}: {exc}")
    except BaseException as exc:  # noqa: BLE001 - 保留原始系統例外並繼續收尾
        catch_non_general(exc, f"side execution raised {type(exc).__name__}: {exc}")
    finally:
        if instance is not None:
            endpoint_path = instance.report_dir / suites.REPORT_ENDPOINTS
            try:
                match_paths = tuple(
                    os.path.realpath(value)
                    for value in suites.release_match_paths(manifest, side)
                )
                pre_stop = release_check.snapshot_from_endpoints(
                    endpoint_path,
                    manifest.release,
                    match_paths=match_paths,
                    clock=clock,
                    not_before=not_before,
                )
            except KeyboardInterrupt as exc:
                catch_interrupt(exc, "釋放快照期間收到 KeyboardInterrupt")
                release = _unknown_release("釋放快照期間收到 KeyboardInterrupt")
            except HarnessError as exc:
                release_error = exc.detail or str(exc)
                release = _failed_release()
                abort("HARNESS_RELEASE_UNCONFIRMED", release_error)
            except Exception as exc:  # noqa: BLE001 - 釋放快照不明不得放行
                release_error = f"snapshot failed: {type(exc).__name__}: {exc}"
                release = _failed_release()
                abort("HARNESS_RELEASE_UNCONFIRMED", release_error)
            except BaseException as exc:  # noqa: BLE001 - 非一般例外後仍須完成實例清理
                catch_non_general(exc, f"release snapshot raised {type(exc).__name__}: {exc}")
                release_error = f"snapshot interrupted: {type(exc).__name__}"
                release = _failed_release()

            if pre_stop is not None:
                try:
                    release = release_check.verify_released(
                        pre_stop,
                        manifest.release,
                        probe=probe,
                        clock=clock,
                        sleep=sleep,
                    )
                except KeyboardInterrupt as exc:
                    catch_interrupt(exc, "釋放驗證期間收到 KeyboardInterrupt")
                    release = _unknown_release("釋放驗證期間收到 KeyboardInterrupt")
                except HarnessError as exc:
                    release_error = exc.detail or str(exc)
                    release = _failed_release()
                    abort("HARNESS_RELEASE_UNCONFIRMED", release_error)
                except Exception as exc:  # noqa: BLE001 - 探測例外不代表已釋放
                    release_error = f"release verification failed: {type(exc).__name__}: {exc}"
                    release = _failed_release()
                    abort("HARNESS_RELEASE_UNCONFIRMED", release_error)
                except BaseException as exc:  # noqa: BLE001 - 仍繼續清理並保留原始例外
                    catch_non_general(exc, f"release verification raised {type(exc).__name__}: {exc}")
                    release_error = f"release verification interrupted: {type(exc).__name__}"
                    release = _failed_release()

            try:
                cleanup_violations = dut_state.cleanup_instance(instance)
            except KeyboardInterrupt as exc:
                catch_interrupt(exc, "實例清理期間收到 KeyboardInterrupt")
                cleanup_violations = ["instance cleanup interrupted"]
            except Exception as exc:  # noqa: BLE001 - 清理失敗阻止下一側
                cleanup_violations = [f"instance cleanup failed: {type(exc).__name__}: {exc}"]
            except BaseException as exc:  # noqa: BLE001 - 記錄原例外後仍完成其餘收尾
                catch_non_general(exc, f"instance cleanup raised {type(exc).__name__}: {exc}")
                cleanup_violations = [f"instance cleanup interrupted: {type(exc).__name__}"]
            if cleanup_violations:
                abort("HARNESS_RELEASE_UNCONFIRMED", "; ".join(cleanup_violations))
            if release is None or not release.released:
                abort("HARNESS_RELEASE_UNCONFIRMED", "release unconfirmed")

            try:
                after = {
                    "bundle_tree_sha256": ab_manifest.bundle_tree_sha256(side.bundle_dir),
                    "runtime_tree_sha256": ab_manifest.runtime_tree_sha256(side.bundle_dir),
                }
            except KeyboardInterrupt as exc:
                catch_interrupt(exc, "釋放後 bundle 指紋檢查期間收到 KeyboardInterrupt")
                abort("HARNESS_MANIFEST_DRIFT", "post-release bundle tree check interrupted")
            except Exception as exc:  # noqa: BLE001 - 釋放後無法重算即視為漂移
                notes.append(f"bundle tree unavailable after side: {type(exc).__name__}: {exc}")
                abort("HARNESS_MANIFEST_DRIFT", "post-release bundle tree check failed")
            except BaseException as exc:  # noqa: BLE001 - 樹檢查失敗不跳過已完成的清理
                catch_non_general(exc, f"post-release bundle tree check raised {type(exc).__name__}: {exc}")
                abort("HARNESS_MANIFEST_DRIFT", "post-release bundle tree check interrupted")
            else:
                if after != trees.get(label):
                    notes.append("bundle tree changed during side")
                    abort("HARNESS_MANIFEST_DRIFT")

            # suite 的 INFRA 狀態要等停止、釋放與清理完成後才成為 abort 原因；
            # 若釋放本身未確認，先保留資源釋放錯誤碼。
            if suite_run is not None and suite_run.status == "INFRA_ERROR":
                abort(_suite_error_code(suite_run), "; ".join(suite_run.notes))

    try:
        finished_at = _timestamp(now)
    except KeyboardInterrupt as exc:
        catch_interrupt(exc, "側別結束時間記錄期間收到 KeyboardInterrupt")
        finished_at = started_at
    except Exception as exc:  # noqa: BLE001 - 時間戳失敗不可丟棄已知側別結果
        notes.append(f"side timestamp failed: {type(exc).__name__}")
        abort("HARNESS_SUITE_INFRA_ERROR", "side timestamp unavailable")
        finished_at = started_at
    except BaseException as exc:  # noqa: BLE001 - 先記錄側別，再重新拋出原例外
        catch_non_general(exc, f"side timestamp raised {type(exc).__name__}: {exc}")
        finished_at = started_at

    result = side_result(finished_at)
    try:
        # 身分已核實時早已收集；其餘側別於完成收尾後記錄（含未核實診斷）。
        record_side(result, collect=True)
    except _NonGeneralEvents as exc:
        catch_collected_events(exc)
    except KeyboardInterrupt as exc:
        catch_interrupt(exc, "側別結果收集期間收到 KeyboardInterrupt")
    except Exception as exc:  # noqa: BLE001 - 收集器例外轉成側別 INFRA 診斷
        abort("HARNESS_SUITE_INFRA_ERROR", f"side result recording failed: {type(exc).__name__}: {exc}")
    except BaseException as exc:  # noqa: BLE001 - 保留原始例外並保全部分側別狀態
        catch_non_general(exc, f"side result recording raised {type(exc).__name__}: {exc}")

    result = side_result(finished_at)
    try:
        record_side(result, collect=False)
    except BaseException as exc:  # noqa: BLE001 - callback 更新失敗時仍重拋已記錄的原例外
        catch_non_general(exc, f"side state update raised {type(exc).__name__}: {exc}")
    first_exception = exception_events[exception_start] if len(exception_events) > exception_start else None
    return result, first_exception


def _collect_findings(
    side: SideResult,
    required_case_ids: set[str],
    out_dir: Path,
    product_failures: list[dict[str, Any]],
    baseline_failures: list[dict[str, Any]],
    unverified_failures: list[dict[str, Any]],
    safety_violations: list[str],
    safety_findings: list[dict[str, Any]],
    notes: list[str],
    candidate_results: list[tuple[str, str | None]],
) -> None:
    if side.suite is None:
        return
    report_ref = side.report_dir.relative_to(out_dir).as_posix()
    found: dict[str, list] | None = None
    first_exception: BaseException | None = None
    non_general_events: list[BaseException] = []
    for attempt in range(2):
        try:
            found = ab_diff.collect_side_findings(
                side.report_dir,
                side=side.label.lower(),
                required_case_ids=required_case_ids,
                round=side.round,
                report_ref=report_ref,
            )
            break
        except BaseException as exc:  # noqa: BLE001 - 單次故障重試以先保全已核實來源
            if first_exception is None:
                first_exception = exc
            if isinstance(exc, Exception):
                candidate_results.append(("INFRA_ERROR", "HARNESS_COMPARATOR_ERROR"))
            else:
                non_general_events.append(exc)
            if attempt == 1:
                detail = f"{side.label} side findings unavailable: {type(exc).__name__}: {exc}"
                notes.append(detail)
    if found is None:
        if non_general_events:
            raise _NonGeneralEvents(tuple(non_general_events))
        return

    if first_exception is not None:
        notes.append(
            f"{side.label} side findings first attempt failed: "
            f"{type(first_exception).__name__}; retry succeeded"
        )

    assert found is not None

    if not side.identity_verified:
        reason = "suite artifact 身分未核實"
        for row in [*found["failures"], *found["unverified_failures"]]:
            diagnostic = {**row, "unverified_reason": reason}
            _append_finding(unverified_failures, diagnostic)
        if found["safety_violations"]:
            notes.append(
                f"{side.label} side safety findings not promoted because {reason}: "
                + ", ".join(found["safety_violations"])
            )
        if not found["failures"] and not found["unverified_failures"] and not found["safety_violations"]:
            notes.append(f"{side.label} side findings not promoted because {reason}")
        if non_general_events:
            # 即使未驗證側的診斷已收集，也須依序傳遞收集重試中的所有非一般例外。
            raise _NonGeneralEvents(tuple(non_general_events))
        return

    target = product_failures if side.label == "B" else baseline_failures
    for row in found["failures"]:
        _append_finding(target, row)
        if side.label == "B":
            candidate_results.append(("FAIL", None))
    for row in found["unverified_failures"]:
        _append_finding(unverified_failures, row)
    for token in found["safety_violations"]:
        if token not in safety_violations:
            safety_violations.append(token)
        record = {"token": token, "round": side.round, "report_ref": report_ref}
        if record not in safety_findings:
            safety_findings.append(record)
            candidate_results.append(("FAIL", None))
    if non_general_events:
        # 重試成功不會消除中斷；先保存來源，再交由側別層按原順序記錄並收尾。
        raise _NonGeneralEvents(tuple(non_general_events))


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


def _initial_reason(violation: str) -> str:
    if violation.startswith(_CASE_SET_PREFIXES):
        return "HARNESS_CASE_SET_INCOMPLETE"
    if violation.startswith(_AUTHORIZATION_PREFIXES):
        return "HARNESS_AUTHORIZATION_MISSING"
    return "HARNESS_MANIFEST_DRIFT"


def _suite_error_code(suite_run: SuiteRun) -> str:
    for note in suite_run.notes:
        for code in ("HARNESS_FAILURE_RETENTION_UNVERIFIED", "HARNESS_OD09_NOT_FROZEN"):
            if note.startswith(code):
                return code
    return "HARNESS_SUITE_INFRA_ERROR"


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


def _final_result(
    rounds: list[RoundResult],
    default_verdict: str,
    default_reason: str | None,
) -> tuple[str, str | None]:
    if not rounds:
        return default_verdict, default_reason
    result = (rounds[0].verdict, rounds[0].reason_code)
    for item in rounds[1:]:
        result = _merge_verdict_results(result, (item.verdict, item.reason_code))
    if default_reason is not None:
        result = _merge_verdict_results(result, (default_verdict, default_reason))
    return result


def _merge_verdict_results(
    current: tuple[str, str | None],
    candidate: tuple[str, str | None],
) -> tuple[str, str | None]:
    """依全域 verdict 優先序合併，平手時保留先成立結果及其 reason_code。"""
    rank = {value: index for index, value in enumerate(VERDICT_PRECEDENCE)}
    current_rank = rank.get(current[0], len(rank))
    candidate_rank = rank.get(candidate[0], len(rank))
    return candidate if candidate_rank < current_rank else current


def _abort_candidate(code: str) -> tuple[str, str]:
    """將每次側別 abort 轉成獨立候選；側別欄位仍由呼叫端保留首次代碼。"""
    if code == "HARNESS_ABORTED":
        return "ABORTED", code
    return "INFRA_ERROR", code


def _exception_candidate(exc: BaseException) -> tuple[str, str]:
    """回傳非一般例外事件對應的候選 verdict。"""
    if isinstance(exc, KeyboardInterrupt):
        return "ABORTED", "HARNESS_ABORTED"
    return "INFRA_ERROR", "HARNESS_SUITE_INFRA_ERROR"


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
