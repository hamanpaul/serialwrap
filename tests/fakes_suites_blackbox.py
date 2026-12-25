"""Task 5B-2（contract-blackbox runner）原始報告產生器與替身。

依 design-5b2 §2（Files）與 §3（紅燈表）：本檔放在獨立新檔，只單向 import ``fakes_suites`` 與
``fakes_ab_diff``，不動 ``fakes_suites.py`` 主體（避免與 T6-1 分支衝突）。

替身只模擬「被 adapter 啟動的 pytest 子行程」真的會寫的三個原始檔：

- ``SW_RESOURCE_REPORT`` 指向的 ``source/l1-results.json``（``l1-results.v1``，形狀同
  ``tests/resource_report_plugin.py::pytest_sessionfinish``，含 ``stage3_context`` 與 ``deployed_content``）；
- ``--junitxml`` 指向的 ``source/junit.xml``；
- ``SW_STAGE3_CLI_LOG`` 指向的 ``source/cli-observations.ndjson``（``stage3-cli-observations.v1``）。
  預設一筆 ``daemon status``；假 repo 處置檔複本中 Linux L1.5 的 VERDICT_ONLY 案（零 CLI 案，自 N3 的
  ``l15_case_scope.verdict_only`` 遷移）預設零筆，也就是 0 位元組的檔（design-newwork §4.3：真實 pytest 跑這些案
  不會有任何 CLI 呼叫）。
- ``SW_STAGE3_INSTANCE_ROOTS`` 指向的 ``source/instance-roots.json``（``stage3-instance-roots.v1``，Stage 3 N1a）：
  只有設了 env 才寫；``--basetemp <dir>`` 在 argv 中時宣告 ``basetemp`` 一個根，否則 ``roots: []``。
  CLI 觀測列中的字串可含 ``<<BASETEMP>>``，替身會換成該次呼叫的 ``--basetemp``（沒有 ``--basetemp`` 時換成每個
  side／round 各自不同的後備路徑），讓測試描述「觀測內容含各自的暫存根」而不必先知道 adapter 選的目錄。
- ``SW_STAGE3_DAEMON_ID_LOG`` 指向的 ``source/daemon-identity.ndjson``（Stage 3 機制設計 r4 ID-4、S-E、S-H）：
  只有設了 env 才寫；預設一列「本側 bundle 的 daemon、role=under_test」。
- ``SW_STAGE3_SOURCE_BUILD_LOG`` 指向的 dev bundle 建置紀錄（S-G）：只有設了 env 且情境指定時才寫。

``source/release-manifest.json`` 複本、``source/invariant-evidence.json``、``runner-observation.json``
envelope 與 identity 列都屬 adapter 的工作，替身不寫。v2 NOT_APPLICABLE 紀錄（Stage 3 機制設計 r4 DP-6、DP-10）
同樣由 adapter 寫；本檔只提供期望值 ``not_applicable_record``，以處置檔位元組計算處置檔 SHA。

假 repo 的 ``contracts/ab_normalization.yaml`` 是 repo 規則檔的位元組複本，並以單檔項目凍結在 ``m.tools``
（design-newwork §4.1 第 3 點：缺少時整側 fail closed）。``contracts/stage3_case_disposition.yaml`` 同樣放入 repo
處置檔的位元組複本，但只有 ``freeze_disposition=True`` 時才以單檔項目凍結在 ``m.tools``（adapter 依這份凍結檔
決定不跑的案；沒有凍結時不套任何處置）。

路徑一律從 env 與 argv 讀，不自行推算；寫檔前先 ``mkdir(parents=True)``。

本檔只寫合成資料，不啟動 pytest、daemon、PTY 或 docker；不 import ``sw_core``，也不在模組層級 import
``tools.stage3.suites``（被測模組）。

``test_fakes_suites_blackbox_*`` 為替身自檢（刻意為綠燈，不依賴被測模組），放在
``tests/test_stage3_suites_blackbox.py``。
"""

from __future__ import annotations

import copy
import dataclasses
import json
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Mapping, Sequence
from unittest import mock

import yaml

import fakes_ab_diff
import fakes_disposition
import fakes_suites as fs
import stage3_fakes as fakes
from tools.stage3 import ab_manifest
from tools.stage3.proc import CmdResult

REPO_ROOT = Path(__file__).resolve().parents[1]
BLACKBOX_SUITE = "contract-blackbox"
RUNNER_DIR = "contract-blackbox"
CLI_LOG_ENV = "SW_STAGE3_CLI_LOG"
INSTANCE_ROOTS_ENV = "SW_STAGE3_INSTANCE_ROOTS"
BASETEMP_TOKEN = "<<BASETEMP>>"
# Stage 3 D-PR3 的接縫名稱只在此定義一份，SB、SBP 共用。
DAEMON_ID_LOG_ENV = "SW_STAGE3_DAEMON_ID_LOG"          # ID-4（設計定名）
DAEMON_IDENTITY_REL = "source/daemon-identity.ndjson"  # ID-4（設計定名）
SIDE_ROLE_ENV = "SW_STAGE3_SIDE_ROLE"                  # ID-7（設計定名）
DAEMON_IMPLEMENTATION_ENV = "SW_STAGE3_DAEMON_IMPLEMENTATION"  # S-J 本側 daemon implementation（測試台段定名）
SOURCE_BUILD_LOG_ENV = "SW_STAGE3_SOURCE_BUILD_LOG"    # S-G（設計定名；每列一個 bundle 的 NDJSON 為紅燈段假設）
EXECUTION_EVIDENCE_ENV = "SW_STAGE3_EXECUTION_EVIDENCE"  # S-I 環境佐證檔（名稱與格式為紅燈段假設）
EXECUTION_EVIDENCE_SCHEMA = "stage3-execution-evidence.v1"
REPORT_ENV = "SW_RESOURCE_REPORT"
CONTEXT_ENV = fs.CONTEXT_ENV
LINUX_EXIT = "S3-L15-RELEASE-AB-LINUX"
WINDOWS_EXIT = "S3-L15-RELEASE-AB-WINDOWS"

# 具名案例（皆在 T1 鎖的 Linux L1.5 出口內，suite＝contract-blackbox）。
PLAIN_BB = "p7-login-creds-fixed-then-attach-ready"
SECOND_BB = "p7-events-rule-crud-and-reload"
THIRD_BB = "s24-xfer-push-roundtrip"
MATRIX_BB = "p7-login-platform-matrix"
# 這 4 個必要 nodeid 只有 cap_posix_pty、沒有平台 marker：被 ``core_portable or posix_only`` selector 濾掉。
OUTSIDE_SELECTOR = (
    "bc02-deferred-context-switch-clear",
    "bc02-normal-replay-53",
    "sc16-console-line-reject-log",
    "sc31-console-stale-context-rust",
)
DEFAULT_VARIANTS: Mapping[str, tuple[str, ...]] = {MATRIX_BB: ("shell", "bcm", "prpl")}

# Stage 3 處置表（D-PR1，自 N3 的 ``l15_case_scope`` 遷移）Linux L1.5 的非 FULL 列各取一案。
# 替身自檢核對這三案在 repo 處置檔的處置碼（處置只能由擁有者裁決改動）。
A_SIDE_BB = "p7-invariants-login-bytes-not-interleaved-with-agent-or-human"   # NA_A（原 not_applicable.a_side，#10）
BOTH_SIDES_BB = "p7-invariants-evidence-insufficient-is-not-pass"             # NA_BOTH（原 both_sides，#9，U2）
VERDICT_ONLY_BB = "s24-flash-baud-mirror"                                     # VERDICT_ONLY（零 CLI）
RULES_REL = "contracts/ab_normalization.yaml"
REPO_RULES = REPO_ROOT / RULES_REL
DISPOSITION_REL = fakes_disposition.CONTRACT_REL
REPO_DISPOSITION = REPO_ROOT / DISPOSITION_REL

# U5：adapter 要求 m.tools 凍結測試碼。凍結清單於紅燈前「未定稿」（design-5b2 U5、s3 2026-12-11 第 2 項），
# 這裡凍結一個超集：實作只要求其中子集即可通過；若要求超集以外的項目，須同步更新本清單。
BLACKBOX_TOOL_TREES = ("tests/contract_blackbox",)
BLACKBOX_TOOL_FILES = (
    "tests/conftest.py",
    "tests/resource_report_plugin.py",
    "tests/liveguard.py",
    "realhw/deployed_content.py",
    # 第 2 輪審查 STAGE3-81fd77b-2：adapter 必要集合補齊執行期依賴後，替身 manifest 同步宣告。
    "tests/ab_env.py",
    "tests/resource_report.py",
    "tests/windows_home_snapshot.py",
    "scripts/rust/event_latency_measure.py",
    "scripts/rust/p7_ab_report.py",
    "scripts/rust/probe_daemon_version.py",
    # 第 3 輪（審查 STAGE3-81fd77b-2 未修項）：選定案 fixture 以子行程執行的 bundle 建置腳本及其呼叫的 repo 內工具。
    "scripts/rust/mkbundle.sh",
    "scripts/rust/check_test_hook_markers.py",
    "scripts/rust/extract_com0com.py",
    "scripts/rust/com0com_digest.py",
    # v053 S3：mkbundle.sh --release-bundle 以 python3 執行的符號目錄工具。
    "scripts/rust/release_symbols.py",
    # v053 E3：mkbundle.sh 組 py/ 的工具。
    "scripts/rust/bundle_python_runtime.py",
    "scripts/rust/third_party_licenses.py",
    "scripts/rust/check_regex_engine.py",
    "scripts/rust/check_link_profile.py",
)

PASS_STDOUT = '{"ok":true,"state":"READY"}'


# ---------------------------------------------------------------- 分母與案例


def lock_case_ids(exit_id: str = LINUX_EXIT, platform: str = "linux") -> list[str]:
    lock = json.loads((REPO_ROOT / "tests" / "acceptance" / "stage3_required_cases.lock.json")
                      .read_text(encoding="utf-8"))
    return list(lock["exits"][exit_id][platform]["case_ids"])


def blackbox_case_ids(exit_id: str = LINUX_EXIT, platform: str = "linux") -> list[str]:
    return fs.cases_with_suite(REPO_ROOT, BLACKBOX_SUITE, within=lock_case_ids(exit_id, platform))


def source_ref_of(case_id: str, repo_root: Path = REPO_ROOT) -> str:
    return str(fs.case_rows(repo_root)[case_id]["source_ref"])


# ---------------------------------------------------------------- 假 repo 與 manifest


def _write_blackbox_stubs(repo: Path) -> None:
    for rel in BLACKBOX_TOOL_TREES:
        stub = repo / rel / "__init__.py"
        stub.parent.mkdir(parents=True, exist_ok=True)
        stub.write_text("# contract_blackbox 測試替身\n", encoding="utf-8", newline="\n")
    for rel in BLACKBOX_TOOL_FILES:
        path = repo / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"# {rel} 測試替身\n", encoding="utf-8", newline="\n")


def blackbox_manifest(
    repo: Path,
    *,
    case_ids: Sequence[str] | None = None,
    freeze_disposition: bool = False,
    **overrides: Any,
) -> tuple[Path, Any]:
    """建立假 repo 與 L1.5 Linux manifest；``m.tools`` 額外凍結測試碼超集（U5）與規則檔單檔項目（N3）。

    ``case_ids=None`` 保留 T1 鎖的完整 Linux L1.5 出口集合（bridge 28 案＋contract-blackbox 57 案）。
    規則檔與處置檔先放入 repo 檔的位元組複本再計算 SHA（不可列入 ``BLACKBOX_TOOL_FILES``：那份清單會被寫成單行替身）。
    ``freeze_disposition=True`` 時處置檔複本另以單檔項目凍結（D-PR1 DP-1）；預設不凍結，讓測試自行附加改寫後的處置檔。
    """
    repo = Path(repo)
    fakes.write_fake_repo(repo, layer="l1.5")
    _write_blackbox_stubs(repo)
    rules = repo / RULES_REL
    rules.parent.mkdir(parents=True, exist_ok=True)
    rules.write_bytes(REPO_RULES.read_bytes())
    disposition = repo / DISPOSITION_REL
    disposition.parent.mkdir(parents=True, exist_ok=True)
    disposition.write_bytes(REPO_DISPOSITION.read_bytes())
    tools: list[dict[str, str]] = [
        {"path": rel, "tree_sha256": fakes.tree_sha256(repo / rel)}
        for rel in ("tools/stage3", "tools/uart_stdio_bridge", "func-test", *BLACKBOX_TOOL_TREES)
    ]
    tools.extend({"path": rel, "sha256": fakes.sha256_file(repo / rel)} for rel in BLACKBOX_TOOL_FILES)
    tools.append({"path": RULES_REL, "sha256": fakes.sha256_file(rules)})
    if freeze_disposition:
        tools.append({"path": DISPOSITION_REL, "sha256": fakes.sha256_file(disposition)})
    values: dict[str, Any] = {"tools": tools}
    values.update(overrides)
    return fs.l15_manifest(repo, case_ids=case_ids, **values)


# ---------------------------------------------------------------- pytest 子行程替身


@dataclass
class BlackboxBehavior:
    """單一 (side, round, case) 的 pytest 子行程替身行為；None／AUTO 表示依 argv／env 產生真實形狀。"""

    outcomes: tuple[str | None, ...] | None = None   # 對應每個 collected nodeid；None 元素＝收集了但沒有結果列
    variants: tuple[str, ...] | None = None          # 參數化變體；None 取 DEFAULT_VARIANTS
    collected: tuple[str, ...] | None = None         # 直接覆寫 collected
    deselected: tuple[str, ...] = ()
    rc: int | None = None                            # 行程退出碼；None＝報告 exit_code
    exit_code: int | None = None                     # 報告 exit_code；None＝全 passed 為 0，否則 1
    timed_out: bool = False                          # True：rc=-1、timed_out，不寫任何檔
    elapsed_s: float = 0.0
    clock_advance: float = 0.0                       # 呼叫時把注入的時鐘推進多少秒
    write_report: bool = True
    write_junit: bool = True
    write_cli_log: bool = True
    write_instance_roots: bool = True
    finished: bool = True
    calls: tuple[Mapping[str, Any], ...] | None = None   # CLI 觀測；None＝一筆 daemon status（VERDICT_ONLY 案為零筆）
    stage3_context: Any = fs.AUTO                    # AUTO：讀 SW_STAGE3_RUN_CONTEXT；None：不寫；dict：原樣寫
    deployed: Any = fs.AUTO                          # 同 fakes_suites.CaseBehavior.deployed
    deployed_patch: Callable[[dict[str, Any]], Any] | None = None
    report_patch: Callable[[dict[str, Any]], Any] | None = None
    side_effect: Callable[[Mapping[str, str]], None] | None = None   # 呼叫時執行（例如竄改檔案）
    daemon_rows: Any = fs.AUTO                       # AUTO：本側 daemon 一列；序列：原樣寫（空＝0 位元組檔）；None：不寫檔
    source_builds: tuple[Mapping[str, Any], ...] = ()    # dev bundle 建置紀錄（S-G）；空＝不寫檔


_PHASES = {
    "passed": ("passed", "passed", "passed"),
    "failed": ("passed", "failed", "passed"),
    "skipped": ("skipped", None, "passed"),
    "error": ("failed", None, "passed"),
    "xfailed": ("passed", "skipped", "passed"),
    "xpassed": ("passed", "passed", "passed"),
}


class BlackboxFake:
    """``RecordingRunner.on("pytest:", …)`` 的效果函式：依 argv／env 寫 pytest 子行程會寫的原始檔。"""

    def __init__(self, repo_root: Path) -> None:
        self.repo_root = Path(repo_root)
        rows = fs.case_rows(self.repo_root)
        self.case_by_nodeid = {
            str(row["source_ref"]): case_id for case_id, row in rows.items()
            if row.get("suite") == BLACKBOX_SUITE and isinstance(row.get("source_ref"), str)
        }
        self.behaviors: dict[tuple[str | None, int | None, str], BlackboxBehavior] = {}
        self.raises: dict[tuple[str | None, int | None, str], BaseException] = {}
        self.invocations: list[dict[str, Any]] = []
        self.written: dict[tuple[str, int, str], dict[str, bytes]] = {}
        self.last: fs._Outcome | None = None
        self.clock: Any = None   # 具 ``value`` 屬性的可推進時鐘（測試注入）
        self._deployed_memo: dict[tuple[str, str], dict[str, Any] | None] = {}
        # 零 CLI 案（處置 VERDICT_ONLY）預設不產生觀測，與真實 pytest 一致；取自假 repo 的處置檔複本。
        self.verdict_only = _verdict_only_cases(self.repo_root)

    # -- 設定

    def set(self, case_id: str, *, side: str | None = None, round: int | None = None,
            **values: Any) -> BlackboxBehavior:
        behavior = BlackboxBehavior(**values)
        self.behaviors[(side, round, case_id)] = behavior
        return behavior

    def raise_on(self, case_id: str, exc: BaseException, *, side: str | None = None,
                 round: int | None = None) -> None:
        self.raises[(side, round, case_id)] = exc

    def behavior(self, side: str, round: int, case_id: str) -> BlackboxBehavior:
        for key in ((side, round, case_id), (side, None, case_id), (None, round, case_id), (None, None, case_id)):
            if key in self.behaviors:
                return self.behaviors[key]
        return BlackboxBehavior()

    def _raise_for(self, side: str, round: int, case_id: str) -> BaseException | None:
        for key in ((side, round, case_id), (side, None, case_id), (None, round, case_id), (None, None, case_id)):
            if key in self.raises:
                return self.raises[key]
        return None

    # -- 效果

    def __call__(self, argv: list[str], env: Mapping[str, str]) -> None:
        nodeids = pytest_nodeids(argv)
        side = env.get("SW_STAGE3_SIDE") or "?"
        round_ = int(env.get("SW_STAGE3_ROUND") or 1)
        case_id = next((self.case_by_nodeid[node] for node in nodeids if node in self.case_by_nodeid), None)
        self.invocations.append({"side": side, "round": round_, "case": case_id, "nodeids": list(nodeids),
                                 "argv": list(argv)})
        if case_id is None:
            self.last = fs._Outcome(rc=4, timed_out=False, elapsed_s=0.0)   # pytest usage error：找不到 nodeid
            return
        exc = self._raise_for(side, round_, case_id)
        if exc is not None:
            raise exc
        behavior = self.behavior(side, round_, case_id)
        if behavior.side_effect is not None:
            behavior.side_effect(env)
        if self.clock is not None and behavior.clock_advance:
            self.clock.value += behavior.clock_advance
        if behavior.timed_out:
            self.last = fs._Outcome(rc=-1, timed_out=True, elapsed_s=behavior.elapsed_s)
            return

        base = nodeids[0]
        variants = DEFAULT_VARIANTS.get(case_id, ()) if behavior.variants is None else behavior.variants
        collected = (list(behavior.collected) if behavior.collected is not None
                     else ([f"{base}[{variant}]" for variant in variants] if variants else [base]))
        outcomes = list(behavior.outcomes) if behavior.outcomes is not None else ["passed"] * len(collected)
        outcomes += ["passed"] * (len(collected) - len(outcomes))
        exit_code = behavior.exit_code if behavior.exit_code is not None else (
            0 if all(value == "passed" for value in outcomes) else 1)
        rc = behavior.rc if behavior.rc is not None else exit_code
        written: dict[str, bytes] = {}

        junit = flag_value(argv, "--junitxml")
        if junit and behavior.write_junit:
            failures = sum(1 for value in outcomes if value in {"failed", "error"})
            text = (
                '<?xml version="1.0" encoding="UTF-8"?>\n'
                f'<testsuites><testsuite name="pytest" tests="{len(collected)}" failures="{failures}">'
                + "".join(f'<testcase name="{node}"/>' for node in collected)
                + "</testsuite></testsuites>\n"
            )
            written["junit"] = _write(Path(junit), text.encode("utf-8"))

        report_path = env.get(REPORT_ENV)
        if report_path and behavior.write_report:
            report = self._report(argv, env, behavior, case_id=case_id, collected=collected,
                                  outcomes=outcomes, exit_code=exit_code)
            if behavior.report_patch is not None:
                patched = behavior.report_patch(report)
                report = report if patched is None else patched
            raw = (json.dumps(report, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode("utf-8")
            written["l1"] = _write(Path(report_path), raw)

        basetemp = basetemp_of(argv)
        cli_path = env.get(CLI_LOG_ENV)
        if cli_path and behavior.write_cli_log:
            fallback = f"/tmp/sw-nobasetemp-{side}-{round_}"
            rows = self._cli_rows(env, behavior, case_id, basetemp or fallback)
            raw = b"".join(fakes_ab_diff._json_bytes(row) for row in rows)
            written["cli"] = _write(Path(cli_path), raw)
        roots_path = env.get(INSTANCE_ROOTS_ENV)
        if roots_path and behavior.write_instance_roots:
            raw = fakes_ab_diff.instance_roots_bytes([("basetemp", basetemp)] if basetemp else [])
            written["roots"] = _write(Path(roots_path), raw)
        identity_path = env.get(DAEMON_ID_LOG_ENV)
        if identity_path and behavior.daemon_rows is not None:
            identity_rows = (daemon_identity_rows(env) if behavior.daemon_rows is fs.AUTO else behavior.daemon_rows)
            raw = b"".join(fakes_ab_diff._json_bytes(dict(row)) for row in identity_rows)
            written["daemon_identity"] = _write(Path(identity_path), raw)
        build_path = env.get(SOURCE_BUILD_LOG_ENV)
        if build_path and behavior.source_builds:
            raw = b"".join(fakes_ab_diff._json_bytes(dict(row)) for row in behavior.source_builds)
            written["source_build"] = _write(Path(build_path), raw)
        self.written[(side, round_, case_id)] = written
        self.last = fs._Outcome(rc=rc, timed_out=False, elapsed_s=behavior.elapsed_s)

    # -- 內容

    def _report(self, argv: Sequence[str], env: Mapping[str, str], behavior: BlackboxBehavior, *,
                case_id: str, collected: Sequence[str], outcomes: Sequence[str | None],
                exit_code: int) -> dict[str, Any]:
        rows: list[dict[str, Any]] = []
        tally = {"passed": 0, "failed": 0, "skipped": 0}
        for nodeid, outcome in zip(collected, outcomes):
            if outcome is None:
                continue
            setup, call, teardown = _PHASES[outcome]
            rows.append({
                "nodeid": nodeid,
                "outcome": outcome,
                "skip_kind": "capability" if outcome in {"skipped", "xfailed"} else None,
                "phases": {"setup": setup, "call": call, "teardown": teardown},
            })
            if outcome in {"passed", "xpassed"}:
                tally["passed"] += 1
            elif outcome in {"failed", "error"}:
                tally["failed"] += 1
            else:
                tally["skipped"] += 1
        context = fs._context_from_env(env) if behavior.stage3_context is fs.AUTO else behavior.stage3_context
        report: dict[str, Any] = {
            "schema_version": 2,
            "format": "l1-results.v1",
            "runner": "pytest",
            "platform": "linux",
            "argv": ["pytest", *list(argv)[3:]],
            "markexpr": "",
            "counts": {"all": tally},
            "resources": {},
            "uart_kind": "pty-fake",
            "not_collected_platform": [],
            "core_portable_platform_skips": [],
            "collected": list(collected),
            "deselected": list(behavior.deselected),
            "results": rows,
            "exit_code": exit_code,
            "finished": bool(behavior.finished),
            "deployed_content": self._deployed(env, behavior),
        }
        if isinstance(context, Mapping):
            report["stage3_context"] = dict(context)
        return report

    def _deployed(self, env: Mapping[str, str], behavior: BlackboxBehavior) -> dict[str, Any] | None:
        cli = env.get("SERIALWRAP_CLI_EXE", "")
        daemon = env.get("SERIALWRAP_DAEMON_EXE", "")
        spec = fs.CaseBehavior(deployed=behavior.deployed, deployed_patch=behavior.deployed_patch)
        if behavior.deployed is fs.AUTO and behavior.deployed_patch is None:
            key = (cli, daemon)
            if key not in self._deployed_memo:
                self._deployed_memo[key] = fs._deployed(spec, cli, [daemon])
            return copy.deepcopy(self._deployed_memo[key])
        return fs._deployed(spec, cli, [daemon])

    def _cli_rows(self, env: Mapping[str, str], behavior: BlackboxBehavior, case_id: str,
                  basetemp: str = "") -> list[dict[str, Any]]:
        if behavior.calls is not None:
            calls = behavior.calls
        elif case_id in self.verdict_only:
            calls = ()
        else:
            calls = ({"args": ("daemon", "status"), "stdout": PASS_STDOUT},)
        cli = env.get("SERIALWRAP_CLI_EXE", "serialwrap")
        default_socket = f"/tmp/sw-bb-{case_id}/run/serialwrapd.sock"
        rows: list[dict[str, Any]] = []
        for index, call in enumerate(calls):
            if "argv" in call:
                argv = list(call["argv"])
            else:
                socket = call.get("socket", default_socket)
                argv = [cli, *([] if socket is None else ["--socket", socket]), *call["args"]]
            rows.append({"call_index": index, "argv": [token.replace(BASETEMP_TOKEN, basetemp) for token in argv],
                         "rc": int(call.get("rc", 0)),
                         "stdout": fill_basetemp_stdout(str(call.get("stdout", PASS_STDOUT)), basetemp)})
        return rows


def daemon_identity_rows(env: Mapping[str, str]) -> list[dict[str, Any]]:
    """本側 daemon 正常啟動一次時 harness 寫的身分列：``live_daemon`` 的量測欄位加 ``role``（ID-4、ID-6）。"""
    return [{**row, "role": "under_test"} for row in fs._live_rows(env.get("SERIALWRAP_CLI_EXE", ""))]


def source_build_row(bundle_root: Path, *, component: str) -> dict[str, Any]:
    """一個 dev bundle 的建置紀錄（S-G）；欄位同 ``stage3-source-build.v1`` 的 ``bundles[]``。"""
    manifest = Path(bundle_root) / "release-manifest.json"
    return {
        "component": component,
        "manifest_path": str(manifest),
        "bundle_manifest_sha256": fakes.sha256_file(manifest),
        "git_revision": fakes_ab_diff.read_json(manifest)["git_revision"],
    }


def write_execution_evidence(path: Path, location: str, **overrides: Any) -> dict[str, Any]:
    """執行包裝層寫的環境佐證（S-I）：地點、容器映像 ID 與旗標摘要；值為 ``None`` 的欄位略去。"""
    document = {
        "schema_version": EXECUTION_EVIDENCE_SCHEMA,
        "execution_location": location,
        "image_id": "sha256:" + "e" * 64,
        "flags_sha256": "f" * 64,
        **overrides,
    }
    document = {key: value for key, value in document.items() if value is not None}
    _write(Path(path), fakes_ab_diff._json_bytes(document))
    return document


def fill_basetemp_stdout(stdout: str, basetemp: str) -> str:
    """把 stdout 中的 ``<<BASETEMP>>`` 換成 basetemp。

    stdout 是 JSON 時，佔位符只會出現在字串常值內，所以填入 JSON 跳脫後的路徑：Windows 路徑的反斜線若原樣填入，
    stdout 會變成不合法的 JSON（``\\U`` 不是合法跳脫，``\\r`` 則會被解成歸位字元）。其餘 stdout 照原文替換。
    """
    if BASETEMP_TOKEN not in stdout:
        return stdout
    try:
        json.loads(stdout)
    except ValueError:
        return stdout.replace(BASETEMP_TOKEN, basetemp)
    return stdout.replace(BASETEMP_TOKEN, json.dumps(basetemp, ensure_ascii=False)[1:-1])


def _write(path: Path, data: bytes) -> bytes:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return data


def flag_value(argv: Sequence[str], name: str) -> str | None:
    for index, token in enumerate(argv):
        if token == name and index + 1 < len(argv):
            return argv[index + 1]
    return None


def basetemp_of(argv: Sequence[str]) -> str | None:
    """argv 中 ``--basetemp <dir>`` 或 ``--basetemp=<dir>`` 的值；沒有則 None。"""
    value = flag_value(argv, "--basetemp")
    if value is not None:
        return value
    for token in argv:
        if token.startswith("--basetemp="):
            return token.partition("=")[2]
    return None


_VALUE_OPTIONS = {"-p", "--junitxml", "-m", "-k", "--confcutdir", "--basetemp", "-c", "--rootdir"}


def pytest_nodeids(argv: Sequence[str]) -> list[str]:
    """取出 ``python -m pytest …`` argv 中的位置參數（nodeid）；選項值不算。"""
    start = 3 if list(argv)[1:3] == ["-m", "pytest"] else 1
    ids: list[str] = []
    skip = False
    for token in list(argv)[start:]:
        if skip:
            skip = False
            continue
        if token in _VALUE_OPTIONS:
            skip = True
            continue
        if token.startswith("-"):
            continue
        ids.append(token)
    return ids


class BlackboxRunner(fs.SuitesRunner):
    """``SuitesRunner`` 加上 pytest 子行程的退出碼／逾時／耗時（行程結果與報告內容分開控制）。"""

    def __init__(self, blackbox: BlackboxFake, functest: fs.FunctestFake | None = None,
                 script: Mapping[str, list[dict[str, Any]]] | None = None) -> None:
        super().__init__(functest, script)
        self.blackbox = blackbox
        self.on("pytest:", blackbox)

    def __call__(
        self,
        argv: Sequence[str],
        *,
        env: Mapping[str, str] | None = None,
        timeout: float | None = None,
        cwd: Path | None = None,
        bytes_output: bool = False,
    ) -> CmdResult:
        self.blackbox.last = None
        result = super().__call__(argv, env=env, timeout=timeout, cwd=cwd, bytes_output=bytes_output)
        if self.calls[-1]["kind"] == "pytest" and self.blackbox.last is not None:
            outcome = self.blackbox.last
            out: Any = b"" if bytes_output else ""
            return CmdResult(rc=outcome.rc, stdout=out, stderr=out, elapsed_s=outcome.elapsed_s,
                             timed_out=outcome.timed_out)
        return result

    def pytest_calls(self) -> list[dict[str, Any]]:
        return [call for call in self.calls if call["kind"] == "pytest"]


def combined_runner(repo_root: Path) -> tuple[BlackboxRunner, BlackboxFake, fs.FunctestFake]:
    """同時模擬 func-test 與 contract-blackbox 兩種子行程的 runner。"""
    functest = fs.FunctestFake(repo_root)
    blackbox = BlackboxFake(repo_root)
    return BlackboxRunner(blackbox, functest), blackbox, functest


def mixed_ab_env(root: Path, blackbox_cases: Sequence[str], **overrides: Any) -> tuple[fs.AbEnv, BlackboxFake]:
    """完整 runner 用的混合環境：``fixture-small`` 的 bridge 案另加 ``blackbox_cases``，兩種子行程都由替身模擬。

    ``run identity missing``、``daemon identity missing`` 只會由 contract-blackbox 案產生，而 ``fixture-small`` 只有
    bridge 案，所以分母要多留這幾案。測試碼替身與規則檔另列入 ``tools`` 凍結（U5、N3）；全部檔案寫完後才取 Git
    快照，``verify_frozen`` 看到的內容與 manifest 一致。不凍結處置檔，兩側都執行全部案例。
    """
    keep = tuple(sorted({*fs.SMALL_DENOMINATOR_CASES, *blackbox_cases}))
    shrink = fs.shrink_l15_denominator
    # 明確傳 case_ids，讓 fakes_suites 的範本快取鍵與一般 fixture-small 不同。
    with mock.patch.object(fs, "shrink_l15_denominator", lambda repo: shrink(repo, keep=keep)):
        env = fs.ab_env(root, denominator="fixture-small", case_ids=list(keep), **overrides)
    repo = env.repo
    _write_blackbox_stubs(repo)
    document = json.loads(env.manifest.read_text(encoding="utf-8"))
    listed = {item["path"] for item in document["tools"]}
    document["tools"].extend({"path": rel, "tree_sha256": fakes.tree_sha256(repo / rel)}
                             for rel in BLACKBOX_TOOL_TREES if rel not in listed)
    document["tools"].extend({"path": rel, "sha256": fakes.sha256_file(repo / rel)}
                             for rel in (*BLACKBOX_TOOL_FILES, RULES_REL) if rel not in listed)
    env.manifest.write_text(json.dumps(document, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    m = ab_manifest.load_manifest(env.manifest, repo_root=repo)
    blackbox = BlackboxFake(repo)
    runner = BlackboxRunner(blackbox, env.functest)
    runner.git = fs.GitSnapshot(repo, fs.repo_snapshot(repo), contract_revision=m.contract_revision,
                                tool_revision=env.tool_revision)
    return dataclasses.replace(env, m=m, runner=runner), blackbox


# ---------------------------------------------------------------- 讀回輔助


def run_dir(report_dir: Path, case_id: str, run_index: int = 1) -> Path:
    return Path(report_dir) / case_id / RUNNER_DIR / str(run_index)


def read_envelope(report_dir: Path, case_id: str) -> dict[str, Any]:
    return fakes_ab_diff.read_json(run_dir(report_dir, case_id) / "runner-observation.json")


def disposition_codes(path: Path = REPO_DISPOSITION, exit_id: str = LINUX_EXIT,
                      platform: str = "linux") -> dict[str, str]:
    """處置檔該（出口, 平台）的 ``{case: 處置碼}``（``yaml.safe_load`` 讀出；替身只讀、不驗證）。"""
    document = yaml.safe_load(Path(path).read_bytes())
    rows = document.get("rows") if isinstance(document, dict) else None
    if not isinstance(rows, list):
        raise ValueError(f"處置檔沒有 rows：{path}")
    return {
        str(row["case_id"]): str(row["disposition"]) for row in rows
        if isinstance(row, dict) and row.get("exit") == exit_id and row.get("platform") == platform
    }


def _verdict_only_cases(repo_root: Path) -> frozenset[str]:
    """假 repo 處置檔複本中 Linux L1.5 的 VERDICT_ONLY 案；沒有處置檔時為空集合（舊形狀的假 repo）。"""
    path = Path(repo_root) / DISPOSITION_REL
    if not path.is_file():
        return frozenset()
    return frozenset(case for case, code in disposition_codes(path).items() if code == "VERDICT_ONLY")


def not_applicable_record(case_id: str, code: str, disposition_path: Path = REPO_DISPOSITION) -> dict[str, Any]:
    """DP-6 的 v2 NA 紀錄期望值；``disposition_sha256`` 為 ``disposition_path`` 位元組的 SHA256。"""
    return fakes_disposition.na_record_v2(
        case_id, runner=RUNNER_DIR, disposition=code,
        disposition_sha256=fakes_disposition.sha256(Path(disposition_path).read_bytes()),
    )


__all__ = [
    "A_SIDE_BB",
    "BASETEMP_TOKEN",
    "BLACKBOX_SUITE",
    "BLACKBOX_TOOL_FILES",
    "BLACKBOX_TOOL_TREES",
    "BOTH_SIDES_BB",
    "BlackboxBehavior",
    "BlackboxFake",
    "BlackboxRunner",
    "CLI_LOG_ENV",
    "CONTEXT_ENV",
    "DEFAULT_VARIANTS",
    "DISPOSITION_REL",
    "INSTANCE_ROOTS_ENV",
    "LINUX_EXIT",
    "MATRIX_BB",
    "OUTSIDE_SELECTOR",
    "PASS_STDOUT",
    "PLAIN_BB",
    "REPORT_ENV",
    "REPO_DISPOSITION",
    "REPO_RULES",
    "RULES_REL",
    "RUNNER_DIR",
    "SECOND_BB",
    "THIRD_BB",
    "VERDICT_ONLY_BB",
    "WINDOWS_EXIT",
    "basetemp_of",
    "blackbox_case_ids",
    "blackbox_manifest",
    "combined_runner",
    "disposition_codes",
    "fill_basetemp_stdout",
    "flag_value",
    "lock_case_ids",
    "mixed_ab_env",
    "not_applicable_record",
    "pytest_nodeids",
    "read_envelope",
    "run_dir",
    "source_ref_of",
]
