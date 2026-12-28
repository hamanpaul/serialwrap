"""L1.5 A/B 報告差分工具。

只讀取兩側報告目錄。正規化依據為 ``contracts/ab_normalization.yaml``；各案的處置（FULL、VERDICT_ONLY、NA_A、
NA_BOTH、EXTERNAL）依 ``contracts/stage3_case_disposition.yaml``，只經 ``tools.stage3.disposition`` 讀取
（Stage 3 機制設計 r4 DP-1、DP-7）。不載入 runner、daemon、P2 bridge 或測試模組。

bridge（L1.5 func-test）的呼叫不依落盤順序逐筆對齊，改依產生端寫在 ``cli.ndjson`` 每列的 op 脈絡配對
（Stage 3 機制設計 r5 §2.②）：

- BR-F2：宣告了 ``poll`` 的呼叫，每個 ``(op_id, poll.key)`` 只留一筆；沒有宣告的呼叫逐筆計數，數量不同就是差異；
- BR-F3：parallel 子步驟依 ``op_id`` 配對，不看完成順序；BR-F4：缺標記的列不猜歸屬，該側證據不完整；
- BR-F6、BR-F7：parallel 內每個 submit 的終態經 ``cmd_id`` 關聯後，以 parent 為單位比無序 multiset；
- BR-N1：比代入前的 ``argv_template``；
- BR-A1、BR-I1、BR-R2、DP-9：每側 run 的身分與 PASS／FAIL 由逐案報告與 release manifest 副本核對。
"""

from __future__ import annotations

import base64
import binascii
import hashlib
import json
import math
import re
import zlib
from collections.abc import Callable, Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath
from typing import Any

import yaml

from tools.stage3 import daemon_identity as _daemon_identity
from tools.stage3 import disposition as _disposition
from tools.stage3 import functest_evidence as _functest_evidence
from tools.stage3.ab_verdict import CaseChanges, FieldScope
from tools.stage3.jsonio import sha256_file
from tools.stage3.reason_codes import HarnessError
from tools.stage3.session_snapshot import valid_date_time, valid_session_snapshot


DIFF_SCHEMA = "stage3-ab-diff.v1"

# ``regression``／``realhw``（L2／L3）的逐案結果在引擎報告裡，它們的 run 目錄只放 NA 紀錄，由
# ``l23_compare`` 判定（T6-2 L2／L3 接線設計 CP-3）。
_RUNNERS = ("bridge", "contract-blackbox", "windows-native", "rust-l1", "regression", "realhw")
# ``comparison.json`` 不在這份清單：要不要求它依處置與報告而定（``_judge_bridge_run``，BR-A1、DP-9）。
_BRIDGE_FILES = (
    "manifest.json",
    "bridge-manifest.json",
    "wire.ndjson",
    "cli.ndjson",
    "daemon.log",
    "wal",
)
_BRIDGE_COMPARISON = "comparison.json"
# BR-R1：adapter 逐 run 寫入的本側 release manifest 副本。
_BRIDGE_RELEASE_COPY = "release-manifest.json"
_BRIDGE_CLI = "cli.ndjson"
# BR-F1、BR-F7：``op_kind`` 的值（``None`` 表示與命令關聯無關），以及終態五欄。
_OP_SUBMIT, _OP_STATUS, _OP_LINKED = "submit", "status", "linked"
_CMD_ID_FLAG = "--cmd-id"
_OUTCOME_FIELDS = ("status", "error_code", "partial", "recovery_action", "exit_code")
# 這些差異說的是「整份呼叫紀錄」，不是某一列；來源要整份 ``cli.ndjson`` 都可信才算核實。
_KIND_CALL_COUNT, _KIND_POLL_PRESENCE, _KIND_OUTCOME_MULTISET = "call_count", "poll_presence", "outcome_multiset"
_COLLECTION_KINDS = frozenset({_KIND_CALL_COUNT, _KIND_POLL_PRESENCE, _KIND_OUTCOME_MULTISET})
# BR-I1：``deployed_content`` 起訖必須相同的兩棵樹。
_DEPLOYED_TREES = ("bundle_tree_sha256", "runtime_tree_sha256")
_RUNNER_FILES: dict[str, tuple[str, ...]] = {
    "contract-blackbox": (
        "source/release-manifest.json",
        "source/l1-results.json",
        "source/junit.xml",
        "source/cli-observations.ndjson",
        "source/invariant-evidence.json",
        "source/instance-roots.json",
    ),
    "windows-native": (
        "source/release-manifest.json",
        "source/l1-results.json",
        "source/junit.xml",
        "source/windows-transport-context.json",
        "source/cli-observations.ndjson",
        "source/invariant-evidence.json",
        "source/instance-roots.json",
    ),
    "rust-l1": (
        "source/release-manifest.json",
        "source/l1-results.json",
        "source/libtest.stdout.txt",
        "source/cli-observations.ndjson",
        "source/invariant-evidence.json",
    ),
}
# N1a（design-newwork §2.2）：非 bridge runner 的實例根由產生端宣告在 source/instance-roots.json。
_ROOTS_RELATIVE = "source/instance-roots.json"
_ROOTS_SCHEMA = "stage3-instance-roots.v1"
_ROOTS_RUNNERS = frozenset({"contract-blackbox", "windows-native"})
_ROOT_LABEL_RE = re.compile(r"[a-z][a-z0-9_-]{0,31}")
_WINDOWS_ROOT_RE = re.compile(r"[A-Za-z]:[\\/]")
_DRIVE_ONLY_RE = re.compile(r"[A-Za-z]:")
# N1a-4：這些路徑一律拒收（太寬，替換會吃掉無關路徑）。
_ROOT_FORBIDDEN = frozenset({"/", "/tmp", "/var/tmp", "/dev/shm", "/home", "/root", "/run", "/var"})
_VALID_VERDICTS = frozenset({"PASS", "FAIL"})
_VALID_RUNNER_OUTCOMES = frozenset({"passed", "failed"})
_SHA256_RE = re.compile(r"[0-9a-f]{64}")
_INSUFFICIENT = "INSUFFICIENT_EVIDENCE"
_EXCEPTION = "EXCEPTION"
_ROOT_SEGMENT_CHARS = "A-Za-z0-9._-"
# N1a-12 補充三：字串中的磁碟機路徑起點（``X:\``、``X:/``）。磁碟機字母須符合規則 4 的左邊界：位於字串開頭，
# 或前一個字元不屬於路徑段字元；不符合時 ``X:`` 只是一般文字（例如 ``file:/`` 的 ``e:/``）。
_DRIVE_PATH_START_RE = re.compile(rf"(?<![{_ROOT_SEGMENT_CHARS}])[A-Za-z]:[\\/]")
_INSTANCE_ENDPOINT_FLAGS = frozenset({"--socket", "--endpoint", "--bench"})
_ENDPOINT_PATH_FLAGS = frozenset({"--socket", "--endpoint"})
_ROOT_VALUE_OPTIONS = frozenset({"--timeout", "--retries"})
_ROOT_SWITCH_OPTIONS = frozenset({"-h", "--help", "--version", "-v", "--verbose"})
_ALLOWED_RULE_KEYS = frozenset({
    "approved_revision",
    "reviewed_by",
    "mappings",
    "g1_exception_message",
    "g2_set_paths",
    "volatile_keys",
    "instance_root_placeholder",
    "b11_foreign_holders_self_snapshot",
    # Stage 3 N1b-1a（design-newwork §3.3 R-M7）：
    "argv_value_options",
    "value_transforms",
    "identity_values",
    "expected_differences",
})

# 0.5.3 提案：種類、命令、欄位與來源均封閉；不得在 YAML 寫任意遮罩。
_BC43_ACTIVITY_CASES = frozenset({
    "brcm-01-login-flow", "co-01-line-buffering", "cowork-01-agent-bad-cmd", "ev-01-spawn-handler",
    "ha-01-human-then-agent", "ha-05-concurrent-submit", "hk-01-special-keys-raw", "hk-02-agent-preempt-human",
    "hk-03-deferred-input-flush", "hk-04-minicom-exit-cleanup", "l15-context-switch-deferred-input",
    "l15-delayed-reply", "l15-dut-reboot-port-alive", "l15-dut-silent", "l15-exclusive-open",
    "l15-half-prompt", "l15-multi-source-contention-cli", "l15-multi-source-contention-console",
    "l15-reboot-min-guard", "l15-reject-zero-tx", "l15-release-inflight", "l15-slow-reader-backpressure",
    "l15-stale-event-delay", "l15-transport-disconnect", "rc-01-interactive-mode-switch",
    "sm-01-attach-to-ready", "sm-04-device-unplug",
})
_BC43_ATTACH_CASES = frozenset({"l15-context-switch-deferred-input", "l15-exclusive-open", "l15-release-inflight"})
_BC43_CONSOLE_CASES = frozenset({
    "co-01-line-buffering", "cowork-01-agent-bad-cmd", "ha-01-human-then-agent", "hk-01-special-keys-raw",
    "hk-02-agent-preempt-human", "hk-03-deferred-input-flush", "hk-04-minicom-exit-cleanup",
    "l15-context-switch-deferred-input", "l15-dut-reboot-port-alive", "l15-multi-source-contention-console",
    "rc-01-interactive-mode-switch",
})
# 逐命令的案例集合取自 N-01 已收集的活動快照；不取 commands × 全部案例的笛卡兒積。
_BC43_ACTIVITY_COMMAND_CASES = {
    ("session", "list"): _BC43_ACTIVITY_CASES,
    ("session", "console-attach"): _BC43_CONSOLE_CASES,
    ("session", "console-detach"): _BC43_CONSOLE_CASES - {"l15-dut-reboot-port-alive", "l15-multi-source-contention-console"},
    ("session", "console-list"): frozenset({"hk-01-special-keys-raw", "hk-04-minicom-exit-cleanup"}),
    ("session", "interactive-open"): frozenset({"l15-context-switch-deferred-input"}),
    ("session", "recover"): frozenset({"l15-context-switch-deferred-input", "l15-stale-event-delay", "l15-dut-silent"}),
    ("session", "activity"): frozenset({"l15-dut-silent"}),
    ("device", "attach"): _BC43_ATTACH_CASES,
    ("device", "release"): _BC43_ATTACH_CASES,
    ("cmd", "submit"): frozenset({"l15-reboot-min-guard"}),
}
_EXPECTED_DIFF_SPECS = {
    "bc43_activity_null_to_value": (
        "BC-43", tuple(_BC43_ACTIVITY_COMMAND_CASES),
        ("last_tx_age_s", "last_tx_at", "last_probe_at"), _BC43_ACTIVITY_CASES,
    ),
    "bc43_attaching_null_to_value": (
        "BC-43", (("device", "attach"),),
        ("attached_real_path", "vtty", "rx_bytes_last_10s", "rx_rate_bps"), _BC43_ATTACH_CASES,
    ),
    "bc43_console_zero_to_one": (
        "BC-43", (("device", "attach"),), ("console_count",), _BC43_ATTACH_CASES,
    ),
    "bc44_rejected_session_added": (
        "BC-44", (("cmd", "submit"),), ("session",),
        frozenset({"l15-reject-zero-tx", "l15-multi-source-contention-cli"}),
    ),
}

# ---------------------------------------------------------------------------
# Stage 3 N1b-1a：規則套用（design-newwork §3.3 R-M1～R-M8 (a)、§3.2 F-14）
# ---------------------------------------------------------------------------
# R-M1／R-M2：mappings 的 kind 與 apply_to（封閉列舉）。
_MAPPING_KINDS = frozenset({"key", "key_suffix"})
_MAPPING_APPLY_TO = frozenset({
    "non_null_string", "non_null_int", "non_null_number", "int_list_elements", "loopback_endpoint",
})
_MAPPING_REQUIRED_KEYS = frozenset({"field", "kind", "apply_to", "placeholder", "reason"})
_MAPPING_OPTIONAL_KEYS = frozenset({"consistent"})
# consistent 的占位符以 ``:n>`` 結尾，``n`` 換成同一 run 內依首次出現順序的編號（R-M3）。
_CONSISTENT_SUFFIX = ":n>"
_LOOPBACK_ENDPOINT_RE = re.compile(r"127\.0\.0\.1:([0-9]{1,5})")
# R-M5：具名轉換（封閉列舉；yaml 只能選名稱，不能寫 regex，§6.5）。
_VALUE_TRANSFORMS = frozenset({"embedded_decimal", "log_filename_timestamp", "wal_ready_nonce", "human_source_client"})
_EMBEDDED_DECIMAL_RE = re.compile(r"[0-9]+(?:\.[0-9]+)?")
_LOG_FILENAME_TS_RE = re.compile(r"_[0-9]{6}-[0-9]{6}\.log\Z")
_READY_NONCE_RE = re.compile(rb"__READY__[0-9a-f]+")
_HUMAN_SOURCE_CLIENT_RE = re.compile(r"human:([0-9a-f]{12})")
_HUMAN_CLIENT_TEMPLATE = "<HUMAN_CLIENT:n>"
_IDENTITY_SOURCE_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)*")
# F-14：WAL 記錄欄位（contracts/wal_record.schema.json 的 properties）上只允許既有已核准的三條映射，
# 以及只綁 payload_b64 的 wal_ready_nonce、只綁 source 的 human_source_client。比較器不在執行期讀 schema
# （12-12 裁決第 1 項：不新增 schema 執行期依賴），所以這裡逐字列出 13 個鍵。
_WAL_RECORD_FIELDS = frozenset({
    "cmd_id", "com", "crc32", "dir", "len", "loss_flag", "meta", "mono_ts_ns", "payload_b64",
    "rotation_failed", "seq", "source", "wall_ts",
})
_APPROVED_WAL_MAPPINGS: dict[str, tuple[str, str, str, bool]] = {
    # field: (kind, apply_to, placeholder, consistent)；approved_revision 4 已核准的內容。
    "wall_ts": ("key", "non_null_string", "<WALL_TS>", False),
    "mono_ts_ns": ("key", "non_null_int", "<MONO_TS_NS>", False),
    "cmd_id": ("key", "non_null_string", "<CMD_ID:n>", True),
}
_TRANSFORM_BOUND_FIELD = {"wal_ready_nonce": "payload_b64", "human_source_client": "source"}
# R-M8 (a)、U-27：只作用於 ``log tail-raw`` 回應的 ``records``。
_TAIL_RAW_COMMAND = ("log", "tail-raw")
_CRC32_RE = re.compile(r"[0-9a-f]{8}")
# T-1～T-4（design-newwork §3.5、§7.2 第 3 點）：原始觀測列的形狀。
_RAW_ROW_KEYS = frozenset({"argv", "call_index", "rc", "stdout"})
_TIMEOUT_ROW_KEYS = _RAW_ROW_KEYS | {"timeout"}
_ERROR_LABEL_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]{0,63}")
# DP-6：NA 紀錄（``stage3-runner-observation.v2``）恰為這些鍵，只出現在任一 runner 的第 1 個 run；v1 NA 紀錄不再接受。
# 原 ``l15_case_scope``（ab_normalization approved_revision 5）已遷移到處置表，規則檔帶這一節一律拒收（未知鍵）。
_NOT_APPLICABLE_VERDICT = _disposition.NA_VERDICT
_RUNNER_OBSERVATION = _disposition.NA_RECORD_FILE
_NOT_APPLICABLE_SCHEMA = _disposition.NA_RECORD_SCHEMA
_NOT_APPLICABLE_RECORD_KEYS = _disposition.NA_RECORD_KEYS
_NOT_APPLICABLE_MARKER_KEYS = _disposition.NA_MARKER_KEYS
# DP-12：S-G 的 dev bundle 建置紀錄（生產端屬 D-PR3）。
_SOURCE_BUILD_RELATIVE = "source/source-build.json"
# ID-4：contract-blackbox 每次啟動 daemon 寫的身分列；DP-10 反向守門用它判斷不執行的（側, 案）其實跑過。
_DAEMON_IDENTITY_RELATIVE = "source/daemon-identity.ndjson"
_SOURCE_BUILD_SCHEMA = "stage3-source-build.v1"
_GIT_REVISION_RE = re.compile(r"[0-9a-f]{40}")
_DIFF_MODES = frozenset({"ab", "bb"})
# 預設的 cases.yaml（DP-6：NA 紀錄的 runner 必須等於該案 suite 對應的 runner）。
_DEFAULT_CASES_PATH = Path(__file__).resolve().parents[2] / "tests" / "acceptance" / "cases.yaml"

# B11 依 `rulings/s3.md` 2026-11-28 擁有者追認；以下期望值只驗證契約未偏離追認內容。
# 比對時一律讀取契約內的值，不以這份期望值作為預設值。
_B11_RULE_KEY = "b11_foreign_holders_self_snapshot"
_B11_EXPECTED_RULE = {
    "commands": [["daemon", "status"], ["health.status"]],
    "require_rc": 0,
    "require_ok": True,
    "key": "foreign_holders",
    "device_prefix": "/dev/",
    "value": "response_top_level_pid",
}


@dataclass(frozen=True)
class _RootEntry:
    """roots 文件的一個項目（含不合法的）：N1a-12 要用「label 出現幾次」與「path 是否重複」判斷可信。"""

    label: str | None  # 非字串的 label 記為 None
    path: str | None  # 非字串的 path 記為 None
    ok: bool  # 通過 N1a-3（鍵、label 正規式）與 N1a-4（path 規則）；不含 label／path 重複的判斷


@dataclass(frozen=True)
class _SideRoots:
    """一側在 N1a-12 下的根證據：是否已知、可信根 T_s（label, path）與不可信字面值 U_s。"""

    known: bool
    trusted: tuple[tuple[str, str], ...] = ()
    untrusted: tuple[str, ...] = ()


class _Leaf(str):
    """正規化後的字串葉；``raw`` 是替換之前的原始字串。

    N1a-12 第 5 點要求「與根有關」在原始葉上判斷，標記必須跟著正規化結果（含 G2 排序後的元素）一起走，
    不得用差異索引回查原樹。這個 ``str`` 子類與一般字串相等、可雜湊、可序列化，所以排序與比較完全不受影響。
    """

    raw: str

    def __new__(cls, value: str, raw: str) -> "_Leaf":
        leaf = super().__new__(cls, value)
        leaf.raw = raw
        return leaf


@dataclass(frozen=True)
class _OpTag:
    """bridge 一筆呼叫的 op 脈絡（BR-F1）：由產生端寫入，比較端不從 argv 或回應推算。"""

    op_id: str
    parent: str | None
    kind: str | None  # submit／status／linked；其他呼叫，或關聯欄位不合格（已記問題）時為 None
    poll_key: str | None
    attempt: int
    final: bool
    template: tuple[Any, ...]
    cmd_ref: str | None
    cmd_origin: str | None
    order: int | None  # mono_start_ns
    lineage_valid: bool  # BR-F7：關聯欄位合格，而且沒有 annotate_error


@dataclass
class _Call:
    argv: list[str]
    rc: int | None
    stdout: str | None
    response: Any = None
    response_valid: bool = False
    source_ref: str = ""
    source_verified: bool = False
    # T-1：合法逾時列記為 rc=None、timed_out=True。
    timed_out: bool = False
    # R-M8 (a)：log tail-raw 回應中完整性驗證不通過的記錄索引（該筆不做任何轉換，差異不得核實）。
    tainted_records: set[int] = field(default_factory=set)
    # U-27：log tail-raw 回應中 mono_ts_ns 不是 ≥ 0 整數（或為 bool）的記錄索引。
    mono_format_bad: list[int] = field(default_factory=list)
    # bridge：本列的 op 脈絡（缺標記時為 None），以及產生端對這次呼叫判定的 error_code（逾時、空輸出、非 JSON 回應）。
    op: _OpTag | None = None
    producer_error: str | None = None


@dataclass
class _Run:
    case_id: str
    runner: str
    path: Path
    report_root: Path
    verdict: str | None = None
    reason: str = ""
    artifacts: dict[str, Any] = field(default_factory=dict)
    invariants: list[dict[str, Any]] = field(default_factory=list)
    calls: list[_Call] = field(default_factory=list)
    problems: list[str] = field(default_factory=list)
    verdict_ref: str = ""
    l1_document: dict[str, Any] | None = None
    l1_report_valid: bool = False
    instance_roots: tuple[str, ...] = ()
    # 宣告根的 label 集合（含不合法項目的 label）；None＝roots 檔缺少、未通過雜湊核對或格式不符，無法比較（N1a-5）。
    declared_labels: frozenset[str] | None = None
    # N1a-12 第 1 點：roots 文件是否「已知」（存在、雜湊相符、可讀、文件本身 schema 合法）。
    roots_known: bool = False
    # N1a-12 第 2 點補註：roots 文件的每個項目（含不合法的）都保留 label、path 與合法與否，依文件順序。
    root_entries: tuple["_RootEntry", ...] = ()
    identity_verified: bool = False
    case_identity_verified: bool = False
    verified_sources: set[str] = field(default_factory=set)
    declared_sources: set[str] = field(default_factory=set)
    invalid_ndjson_sources: set[str] = field(default_factory=set)
    invalid_ndjson_lines: dict[str, set[int]] = field(default_factory=dict)
    verified_cli_lines: set[str] = field(default_factory=set)
    cli_collection_verified: bool = False
    verified_l1_result_indices: set[int] = field(default_factory=set)
    failure_ref: str = ""
    failure_reason: str = ""
    failure_verified: bool = False
    failure_records: list[dict[str, Any]] = field(default_factory=list)
    invariant_failures: list[dict[str, Any]] = field(default_factory=list)
    unverified_invariant_failures: list[dict[str, Any]] = field(default_factory=list)
    case_map: dict[str, str] | None = None
    # DP-6：runner-observation.json 的 verdict 為 NOT_APPLICABLE 時保存原文件與 run 目錄項目名（任何 runner）；
    # 這種 run 不走一般載入，是否合法由 diff_l15 依處置表判定。
    na_record: dict[str, Any] | None = None
    na_entries: tuple[str, ...] = ()
    # NA 紀錄所在的 run 目錄另有 daemon 身分列（ID-4）：引擎其實跑過這一案（DP-10）。
    na_daemon_identity: bool = False
    # V-1／V-2、DP-8：本 run 是否以 verdict-only 載入（VO 案與 NA_A 的 B 側），以及是否帶任何 CLI 觀測。
    verdict_only: bool = False
    observations_present: bool = False
    # N1b-1a R-M6：已核實的 source/release-manifest.json（未核實時為 None）；bridge 為 BR-R2 核實過的副本。
    release_manifest: dict[str, Any] | None = None
    # BR-A1：func-test 報告對本 run 的 FAIL 已核對；``report_ref`` 指向該筆 result。
    report_fail_verified: bool = False
    report_ref: str = ""
    # BR-A1：可核對的 FAIL 而且沒有比較檔（步驟中途失敗）；這一對 run 不比較，FAIL 只由逐側紀錄保住。
    report_only_fail: bool = False
    # BR-F2、BR-F3：折疊並排序後的呼叫；``calls`` 仍是全部原始列（安全檢查、U-27、實例根都看全部列）。
    op_view: tuple[_Call, ...] = ()
    # BR-F7：``cmd_id`` → 來源 submit 列、``cmd_id`` → 決定終態的 status 列，以及關聯是否成立。
    command_sources: dict[str, _Call] = field(default_factory=dict)
    command_observations: dict[str, _Call] = field(default_factory=dict)
    lineage_verified: bool = False

    @property
    def run_index(self) -> str:
        return self.path.name

    def ref(self, relative: str, fragment: str = "") -> str:
        root_relative = self.path.relative_to(self.report_root).as_posix()
        result = f"{root_relative}/{relative}" if relative else root_relative
        return f"{result}{fragment}"


def _harness(detail: str) -> HarnessError:
    return HarnessError("HARNESS_COMPARATOR_ERROR", detail)


def _read_bytes(path: Path) -> bytes:
    return Path(path).read_bytes()


def _json_document(path: Path, run: _Run, relative: str, *, required: bool = True) -> Any:
    if not path.is_file():
        if required:
            _add_problem(run.problems, f"missing source file: {relative}")
        return None
    try:
        return json.loads(_read_bytes(path).decode("utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError, RecursionError):
        _add_problem(run.problems, f"invalid JSON: {relative}")
        return None


def _json_object(path: Path, run: _Run, relative: str, *, required: bool = True) -> dict[str, Any] | None:
    document = _json_document(path, run, relative, required=required)
    if document is None:
        return None
    if not isinstance(document, dict):
        _add_problem(run.problems, f"invalid JSON object: {relative}")
        return None
    return document


def _add_problem(problems: list[str], message: str) -> None:
    if message not in problems:
        problems.append(message)


def _run_key(name: str) -> tuple[int, int, str]:
    if name.isascii() and name.isdecimal():
        return (0, int(name), name)
    return (1, 0, name)


def load_case_runs(report_dir: Path) -> dict[str, list[Path]]:
    """載入 ``_RUNNERS`` 各 runner 的 run 目錄，並依 case 及 run 序號排序。"""
    try:
        root = Path(report_dir)
    except (TypeError, ValueError) as exc:
        raise _harness(f"報告目錄參數無效：{exc}") from exc
    if not root.exists():
        return {}
    if not root.is_dir():
        raise _harness("報告目錄不是目錄")
    found: dict[str, list[Path]] = {}
    try:
        case_dirs = sorted((entry for entry in root.iterdir() if entry.is_dir()), key=lambda item: item.name)
        for case_dir in case_dirs:
            case_runs: list[Path] = []
            for runner in _RUNNERS:
                runner_dir = case_dir / runner
                if runner_dir.is_dir():
                    case_runs.extend(path for path in runner_dir.iterdir() if path.is_dir())
            if case_runs:
                found[case_dir.name] = sorted(case_runs, key=lambda item: (_run_key(item.name), item.parent.name))
    except OSError as exc:
        raise _harness(f"無法列舉報告目錄：{exc}") from exc
    return found


def _runner_for_path(path: Path) -> str:
    return path.parent.name


def _safe_relative(value: Any) -> str | None:
    if not isinstance(value, str) or not value or "\\" in value:
        return None
    parsed = PurePosixPath(value)
    if parsed.is_absolute() or any(part in {"", ".", ".."} for part in parsed.parts):
        return None
    return parsed.as_posix()


def _ensure_required_files(run: _Run, files: Iterable[str]) -> bool:
    complete = True
    for relative in files:
        candidate = run.path / Path(*PurePosixPath(relative).parts)
        if relative == "wal":
            exists = candidate.is_dir()
        else:
            exists = candidate.is_file()
        if not exists:
            _add_problem(run.problems, f"missing source file: {relative}")
            complete = False
    return complete


def _nonempty_string(value: Any) -> bool:
    return isinstance(value, str) and bool(value)


def _nested(value: Any, *parts: str) -> Any:
    current = value
    for part in parts:
        if not isinstance(current, Mapping):
            return None
        current = current.get(part)
    return current


def _valid_sha256(value: Any) -> bool:
    return isinstance(value, str) and _SHA256_RE.fullmatch(value) is not None


def _check_identity_fields(run: _Run) -> bool:
    """依 daemon implementation 驗證適用的 artifact 身分欄位。"""
    valid = True
    for dotted in ("cli.sha256", "release_manifest_sha256"):
        value = _nested(run.artifacts, *dotted.split("."))
        if not _valid_sha256(value):
            _add_problem(run.problems, f"missing artifact identity: artifacts.{dotted}")
            valid = False
    implementation = _nested(run.artifacts, "daemon", "implementation")
    if not isinstance(implementation, str) or implementation not in {"python", "rust"}:
        _add_problem(run.problems, "missing artifact identity: artifacts.daemon.implementation")
        valid = False
    if implementation == "python":
        tree_sha = _nested(run.artifacts, "daemon", "tree_sha256")
        if not _valid_sha256(tree_sha):
            _add_problem(run.problems, "missing artifact identity: artifacts.daemon.tree_sha256")
            valid = False
    elif implementation == "rust":
        daemon_sha = _nested(run.artifacts, "daemon", "sha256")
        if not _valid_sha256(daemon_sha):
            _add_problem(run.problems, "missing artifact identity: artifacts.daemon.sha256")
            valid = False
    return valid


def _load_bridge_release_manifest(run: _Run, manifest: Mapping[str, Any]) -> bool:
    """BR-R2：核對 run 目錄的 release manifest 副本；三項都通過才設 ``run.release_manifest``。

    副本 SHA 等於 ``artifacts.release_manifest_sha256``、等於 ``deployed_content`` 起訖兩筆的
    ``release_manifest_sha256``，且內容是 JSON 物件。任一項不符（含副本缺檔）記 ``bridge release manifest mismatch``。
    """
    artifacts = manifest.get("artifacts")
    declared = [
        _nested(artifacts, "release_manifest_sha256"),
        *(_nested(artifacts, "deployed_content", moment, "release_manifest_sha256") for moment in ("start", "end")),
    ]
    try:
        raw = _read_bytes(run.path / _BRIDGE_RELEASE_COPY)
        document = json.loads(raw.decode("utf-8"))
    except (OSError, ValueError, RecursionError):
        raw, document = b"", None
    actual = hashlib.sha256(raw).hexdigest()
    if not isinstance(document, dict) or any(value != actual for value in declared):
        _add_problem(run.problems, "bridge release manifest mismatch")
        return False
    run.release_manifest = document
    return True


def _check_bridge_identity(run: _Run, manifest: Mapping[str, Any]) -> bool:
    """BR-I1：逐值核對一個 bridge run 的身分；回傳是否全部成立（含 BR-R2 已通過）。

    - CLI SHA 等於 release manifest 的 ``components.cli.sha256``；
    - ``deployed_content`` 起訖兩筆的 bundle 樹與 runtime 樹相同；
    - ``daemon_live`` 每一筆經共用分類器 ``daemon_identity.classify`` 判定後，都等於 release manifest 宣告的
      ``implementation``；bundle 根目錄取 ``deployed_content.start.install_dir``。沒有任何量測視為不符。

    BR-I2：``artifacts.daemon.implementation`` 是 func-test 依 argv 自報的標籤（真實的 A 包會被標成 rust，設計 P-16），
    只檢查欄位在不在，不拿它的值做任何判定。func-test 依同一個標籤只填 ``sha256`` 或 ``package_tree_sha256`` 其中一個，
    所以也不能依 release manifest 的宣告要求其中某一個：兩個都不合法才算缺。執行中的 daemon 是誰由 ``daemon_live`` 核對。
    """
    valid = run.release_manifest is not None

    def missing(dotted: str) -> None:
        nonlocal valid
        _add_problem(run.problems, f"missing artifact identity: artifacts.{dotted}")
        valid = False

    def mismatch(name: str) -> None:
        nonlocal valid
        _add_problem(run.problems, f"bridge identity mismatch: {name}")
        valid = False

    cli_sha = _nested(run.artifacts, "cli", "sha256")
    if not _valid_sha256(cli_sha):
        missing("cli.sha256")
    if not _valid_sha256(run.artifacts.get("release_manifest_sha256")):
        missing("release_manifest_sha256")
    if not _nonempty_string(_nested(run.artifacts, "daemon", "implementation")):
        missing("daemon.implementation")
    declared = _nested(run.release_manifest, "components", "daemon", "implementation")
    daemon_hashes = ("sha256", "tree_sha256")
    if not any(_valid_sha256(_nested(run.artifacts, "daemon", name)) for name in daemon_hashes):
        for name in daemon_hashes:
            missing(f"daemon.{name}")

    content = _nested(manifest, "artifacts", "deployed_content")
    for name in _DEPLOYED_TREES:
        start = _nested(content, "start", name)
        if not _valid_sha256(start) or start != _nested(content, "end", name):
            mismatch(f"deployed_content.{name}")
    if run.release_manifest is None:
        return False  # 沒有可信的宣告可以比；BR-R2 已記問題
    if _valid_sha256(cli_sha) and cli_sha != _nested(run.release_manifest, "components", "cli", "sha256"):
        mismatch("artifacts.cli.sha256")
    root = _nested(content, "start", "install_dir")
    rows = _nested(content, "daemon_live")
    if (
        not isinstance(declared, str)
        or not isinstance(root, str) or not _is_absolute_root_path(root)
        or not isinstance(rows, list) or not rows
        or any(_daemon_identity.classify(row, run.release_manifest, root) != (declared, None) for row in rows)
    ):
        mismatch("daemon_live")
    return valid


def _bridge_artifacts(manifest: Mapping[str, Any]) -> dict[str, Any]:
    artifacts = manifest.get("artifacts")
    if not isinstance(artifacts, Mapping):
        return {}
    cli = artifacts.get("cli")
    daemon = artifacts.get("daemon")
    return {
        "cli": {"sha256": _nested(cli, "sha256")},
        "daemon": {
            "implementation": _nested(daemon, "implementation"),
            "sha256": _nested(daemon, "sha256"),
            "tree_sha256": _nested(daemon, "package_tree_sha256"),
        },
        "release_manifest_sha256": artifacts.get("release_manifest_sha256"),
    }


def _read_ndjson(path: Path, run: _Run, relative: str) -> list[tuple[int, dict[str, Any]]]:
    if not path.is_file():
        run.invalid_ndjson_sources.add(relative)
        return []
    try:
        raw = _read_bytes(path)
    except OSError:
        _add_problem(run.problems, f"unreadable source file: {relative}")
        run.invalid_ndjson_sources.add(relative)
        return []
    rows: list[tuple[int, dict[str, Any]]] = []
    if not raw:
        # 0 位元組的 NDJSON 是零列（與 `_ndjson_line_count(b"") == 0` 一致），
        # 不是一列空白；是否允許零列由呼叫端依案件清單判定（V-1／V-3）。
        return rows
    raw_lines = raw.split(b"\n")
    for line_number, raw_line in enumerate(raw_lines, start=1):
        if not raw_line.strip():
            if line_number != len(raw_lines) or not raw.endswith(b"\n"):
                _add_problem(run.problems, f"empty NDJSON row: {relative}#L{line_number}")
                run.invalid_ndjson_sources.add(relative)
                run.invalid_ndjson_lines.setdefault(relative, set()).add(line_number)
            continue
        try:
            value = json.loads(raw_line.decode("utf-8"))
        except (UnicodeError, json.JSONDecodeError, RecursionError):
            _add_problem(run.problems, f"invalid JSON: {relative}#L{line_number}")
            run.invalid_ndjson_sources.add(relative)
            run.invalid_ndjson_lines.setdefault(relative, set()).add(line_number)
            continue
        if not isinstance(value, dict):
            _add_problem(run.problems, f"invalid JSON object: {relative}#L{line_number}")
            run.invalid_ndjson_sources.add(relative)
            run.invalid_ndjson_lines.setdefault(relative, set()).add(line_number)
            continue
        rows.append((line_number, value))
    return rows


def _ndjson_line_count(raw: bytes) -> int:
    """回傳原始 NDJSON 的實體列數，保留損毀列所佔的位置。"""
    if not raw:
        return 0
    return len(raw.split(b"\n")) - (1 if raw.endswith(b"\n") else 0)


def _parse_stdout(run: _Run, stdout: Any, relative_ref: str) -> tuple[Any, bool]:
    if not isinstance(stdout, str):
        return None, False
    try:
        return json.loads(stdout), True
    except (ValueError, json.JSONDecodeError, RecursionError):
        _add_problem(run.problems, f"invalid JSON: {relative_ref}")
        return None, False


def _parse_bridge_calls(run: _Run) -> None:
    relative = _BRIDGE_CLI
    cli_path = run.path / relative
    rows = _read_ndjson(cli_path, run, relative)
    try:
        raw_bytes = _read_bytes(cli_path)
    except OSError:
        raw_bytes = b""
    line_count = _ndjson_line_count(raw_bytes)
    rows_by_line = dict(rows)
    complete = (
        cli_path.is_file()
        and relative in run.verified_sources
        and relative not in run.invalid_ndjson_sources
        and bool(raw_bytes)
        and raw_bytes.endswith(b"\n")
        and line_count == len(rows)
        and bool(rows)
    )
    for line_number in range(1, line_count + 1):
        ref = run.ref(relative, f"#L{line_number}")
        row = rows_by_line.get(line_number)
        if row is None:
            run.calls.append(_Call(
                argv=[], rc=None, stdout=None, response_valid=False,
                source_ref=ref, source_verified=False,
            ))
            continue
        argv = row.get("argv")
        rc = row.get("rc")
        stdout = row.get("stdout")
        argv_valid = isinstance(argv, list) and all(isinstance(token, str) for token in argv)
        argv_valid = argv_valid and bool(argv) and _has_logical_command(argv)
        if not argv_valid:
            _add_problem(
                run.problems,
                f"missing required observation: cli_observations[{len(run.calls)}].argv ({ref})",
            )
        rc_valid = isinstance(rc, int) and not isinstance(rc, bool)
        if not rc_valid:
            _add_problem(run.problems, f"missing required observation: cli_observations[{len(run.calls)}].rc")
            rc = None
        stdout_valid = isinstance(stdout, str)
        if not stdout_valid:
            _add_problem(run.problems, f"missing required observation: cli_observations[{len(run.calls)}].stdout")
        response, response_valid = _parse_stdout(run, stdout, ref)
        line_verified = (
            relative in run.verified_sources
            and line_number not in run.invalid_ndjson_lines.get(relative, set())
            and argv_valid and rc_valid and stdout_valid
        )
        if line_verified:
            run.verified_cli_lines.add(ref)
        producer_error = _nested(row.get("response"), "error_code")
        run.calls.append(_Call(
            argv=list(argv) if argv_valid else [],
            rc=rc,
            stdout=stdout if isinstance(stdout, str) else None,
            response=response,
            response_valid=response_valid,
            source_ref=ref,
            source_verified=line_verified,
            op=_op_tag(run, row, ref, _accepted_cmd_id(rc, response if response_valid else None)),
            producer_error=producer_error if isinstance(producer_error, str) else None,
        ))
    if not rows:
        _add_problem(run.problems, "missing required observation: cli.ndjson")
    run.observations_present = line_count > 0
    tags_verified = _fold_bridge_calls(run)
    _link_bridge_commands(run, tags_verified)
    run.cli_collection_verified = complete and tags_verified and all(call.source_verified for call in run.calls)
    run.instance_roots = _instance_roots(run)


def _accepted_cmd_id(rc: int | None, response: Any) -> str | None:
    """這次呼叫完成（有 rc）、回應 ``ok`` 為真且帶非空 ``cmd_id`` 時回傳它；判準與產生端寫 ``cmd_origin`` 相同。"""
    if rc is None or not isinstance(response, Mapping) or response.get("ok") is not True:
        return None
    cmd_id = response.get("cmd_id")
    return cmd_id if _nonempty_string(cmd_id) else None


def _caller_argv(row: Mapping[str, Any]) -> list[str] | None:
    """還原產生端決定標記時看到的 argv（呼叫者給 ``cli_run`` 的那一份）。落盤只有兩種形狀：

    | 結果分支 | 落盤的 ``argv`` | 還原方式 |
    |---|---|---|
    | 逾時（``error_code`` 為 ``CLI_TIMEOUT``，沒有 ``response`` 欄） | 呼叫者的原 argv | 直接使用 |
    | 其餘（正常、空輸出、非 JSON、非物件） | ``[啟動器..., --socket 或 --endpoint, 值, *原 argv]`` | 扣到第一組路由參數為止 |

    呼叫者自己帶的全域選項一律保留：產生端的對照表只看原 argv 的前兩個 token。
    """
    argv = row.get("argv")
    if not isinstance(argv, list) or not all(isinstance(token, str) for token in argv):
        return None
    if row.get("error_code") == "CLI_TIMEOUT" and "response" not in row:
        return argv
    injected = next((index for index, token in enumerate(argv) if token in _ENDPOINT_PATH_FLAGS), None)
    return _argv_without_cli_path(argv) if injected is None else argv[injected + 2:]


def _argv_lineage(row: Mapping[str, Any]) -> tuple[str | None, str | None]:
    """由同一列的 argv 算出應有的 ``(op_kind, cmd_ref)``（BR-F1 的固定對照表）。只供核對標記，不供關聯。

    取第一個 ``--cmd-id``；``--cmd-id 值`` 與 ``--cmd-id=值`` 相同，``--cmd-id=`` 是有旗標、沒有值。
    """
    tokens = _caller_argv(row)
    if tokens is None:
        return None, None
    if tokens[:2] == ["cmd", "submit"]:
        return _OP_SUBMIT, None
    prefix = f"{_CMD_ID_FLAG}="
    position = next(
        (index for index, token in enumerate(tokens) if token == _CMD_ID_FLAG or token.startswith(prefix)), None,
    )
    if position is None:
        return None, None
    if tokens[position] == _CMD_ID_FLAG:
        value = tokens[position + 1] if position + 1 < len(tokens) else None
    else:
        value = tokens[position][len(prefix):] or None
    return _OP_STATUS if tokens[:2] == ["cmd", "status"] else _OP_LINKED, value


def _op_tag(run: _Run, row: Mapping[str, Any], ref: str, accepted_cmd_id: str | None) -> _OpTag | None:
    """BR-F4、BR-F7：讀一列的 op 脈絡；缺欄或形狀不合就記問題，不退回解析 argv 或時間歸屬。

    - 缺 ``op_id``、缺 ``parent_op_id`` 欄位（parallel 子步驟無從辨認）、``poll`` 或 ``argv_template`` 不合格 →
      ``bridge cli row untagged``，回傳 ``None``；
    - 關聯欄位不合格 → ``bridge command lineage untagged: <op_id>``，該列不參與命令關聯。argv 與回應只用來核對完整性：
      帶 ``--cmd-id`` 的列必須有 ``cmd_ref`` 欄位，而且不得宣告成與命令無關；``op_kind``、``cmd_ref`` 必須與 argv
      一致，``cmd_origin`` 必須等於回應實際接受的 ``cmd_id``（``accepted_cmd_id``，沒有就是 null）。矛盾時不改用
      推得的值。``annotate_error`` 的列另有專屬問題，且 ``cmd_origin`` 依 BR-F1 固定為 null，不核對。
    """
    op_id = row.get("op_id")
    parent = row.get("parent_op_id", _ABSENT)
    poll = row.get("poll", _ABSENT)
    template = row.get("argv_template")
    poll_valid = poll is None or (
        isinstance(poll, Mapping)
        and _nonempty_string(poll.get("key"))
        and type(poll.get("attempt")) is int and poll["attempt"] >= 0
        and type(poll.get("final")) is bool
    )
    if (
        not _nonempty_string(op_id)
        or not (parent is None or _nonempty_string(parent))
        or not poll_valid
        or not isinstance(template, list)
    ):
        _add_problem(run.problems, f"bridge cli row untagged: {ref}")
        return None
    if "annotate_error" in row:
        _add_problem(run.problems, f"bridge cli row annotate error: {op_id}")
    kind = row.get("op_kind", _ABSENT)
    cmd_ref = row.get("cmd_ref")
    origin = row.get("cmd_origin", _ABSENT)
    argv = row.get("argv")
    names_command = isinstance(argv, list) and any(
        isinstance(token, str) and (token == _CMD_ID_FLAG or token.startswith(f"{_CMD_ID_FLAG}=")) for token in argv
    )
    if kind is None:
        linked = not names_command
    elif kind == _OP_SUBMIT:
        linked = origin is None or _nonempty_string(origin)
    else:
        linked = kind in (_OP_STATUS, _OP_LINKED) and _nonempty_string(cmd_ref)
    expected_kind, expected_ref = _argv_lineage(row)
    if kind != expected_kind or (kind in (_OP_STATUS, _OP_LINKED) and cmd_ref != expected_ref):
        linked = False
    if kind == _OP_SUBMIT and "annotate_error" not in row and origin != accepted_cmd_id:
        linked = False
    if not linked or (names_command and "cmd_ref" not in row):
        _add_problem(run.problems, f"bridge command lineage untagged: {op_id}")
        kind = _ABSENT
    order = row.get("mono_start_ns")
    return _OpTag(
        op_id=op_id,
        parent=parent,
        kind=None if kind is _ABSENT else kind,
        poll_key=None if poll is None else poll["key"],
        attempt=0 if poll is None else poll["attempt"],
        final=False if poll is None else poll["final"],
        template=tuple(template),
        cmd_ref=cmd_ref if kind in (_OP_STATUS, _OP_LINKED) else None,
        cmd_origin=origin if kind == _OP_SUBMIT else None,
        order=order if type(order) is int else None,
        lineage_valid=kind is not _ABSENT and "annotate_error" not in row,
    )


def _fold_bridge_calls(run: _Run) -> bool:
    """BR-F2、BR-F3：由全部呼叫算出 ``run.op_view``；回傳每一列的標記是否都可信。

    - 同一 ``(op_id, poll.key)`` 只留 ``final`` 為真的那筆，沒有就留 ``attempt`` 最大的那筆；沒有宣告 ``poll`` 的
      呼叫一筆都不折疊。只看產生端的宣告，不看命令名稱或回應內容；
    - 排序：群組（parallel 的 parent，或頂層的 op）依首次出現的順序，群組內依 ``op_id``，同一 op 內依落盤順序。
      consistent 占位符依這個順序編號，所以 parallel 的完成順序不影響編號；
    - 同一 ``(op_id, poll.key)`` 有多筆 ``final``、重複的 ``attempt``、``final`` 之後還有嘗試，或同一 ``op_id`` 有兩個
      parent：標記互相矛盾，記 ``bridge cli row tag conflict: <op_id>``，不判定哪一筆才對。
    """
    trusted = all(call.op is not None for call in run.calls)
    tagged = [(call, call.op) for call in run.calls if call.op is not None]
    parents: dict[str, str | None] = {}
    polls: dict[tuple[str, str], list[tuple[_Call, _OpTag]]] = {}
    conflicts: list[str] = []
    for call, op in tagged:
        if parents.setdefault(op.op_id, op.parent) != op.parent:
            conflicts.append(op.op_id)
        if op.poll_key is not None:
            polls.setdefault((op.op_id, op.poll_key), []).append((call, op))
    kept_polls: set[str] = set()
    for (op_id, _key), attempts in polls.items():
        kept, kept_op = max(attempts, key=lambda item: (item[1].final, item[1].attempt))
        kept_polls.add(kept.source_ref)
        if (
            sum(op.final for _call, op in attempts) > 1
            or len({op.attempt for _call, op in attempts}) != len(attempts)
            or kept_op.attempt != max(op.attempt for _call, op in attempts)
        ):
            conflicts.append(op_id)
    for op_id in dict.fromkeys(conflicts):
        _add_problem(run.problems, f"bridge cli row tag conflict: {op_id}")
    kept_calls = [(call, op) for call, op in tagged if op.poll_key is None or call.source_ref in kept_polls]
    first: dict[str, int] = {}
    for position, (_call, op) in enumerate(kept_calls):
        first.setdefault(op.parent or op.op_id, position)
    kept_calls.sort(key=lambda item: (first[item[1].parent or item[1].op_id], item[1].op_id))
    run.op_view = tuple(call for call, _op in kept_calls)
    return trusted and not conflicts


def _usable_response(call: _Call) -> Mapping[str, Any] | None:
    """這次呼叫有完整結果（有 rc）且回應是 JSON 物件時回傳該回應；逾時、空輸出與非 JSON 回應為 ``None``。"""
    return call.response if call.rc is not None and call.response_valid and isinstance(call.response, Mapping) else None


def _is_command_observation(call: _Call) -> bool:
    """BR-F7 有效觀測：回應的 ``ok`` 為真，且 ``command`` 是含 ``status`` 鍵的物件。一律以遮罩前的原始回應判定。"""
    response = _usable_response(call)
    command = None if response is None else response.get("command")
    return response is not None and response.get("ok") is True and isinstance(command, Mapping) and "status" in command


def _link_bridge_commands(run: _Run, trusted: bool) -> None:
    """BR-F7：建立 ``cmd_id`` → submit 的來源表，核對每個 status／linked 列，並選出每個命令決定終態的那一列。
    ``trusted`` 是 ``_fold_bridge_calls`` 的結果；任一列的標記或關聯不成立，``run.lineage_verified`` 就是假。

    終態只看折疊後的 ``status`` 列：有有效觀測就取最後一筆有效觀測，否則取最後一筆查詢失敗；之後的查詢失敗不覆蓋
    先前的有效觀測。``linked`` 列（例如 cancel）只關聯，不提供終態。「最後」依 ``mono_start_ns``。
    """
    failures: list[str] = []
    for call in run.calls:
        if call.op is not None and call.op.cmd_origin is not None:
            if call.op.cmd_origin in run.command_sources:
                failures.append(f"bridge command lineage duplicate: {call.op.cmd_origin}")
            run.command_sources.setdefault(call.op.cmd_origin, call)
    for call in run.calls:
        if call.op is not None and call.op.cmd_ref is not None and call.op.cmd_ref not in run.command_sources:
            failures.append(f"bridge command lineage orphan: {call.op.op_id}")
    kept = {call.source_ref for call in run.op_view}
    queries: dict[str, list[_Call]] = {}
    for call in run.calls:
        if call.source_ref in kept and call.op is not None and call.op.kind == _OP_STATUS:
            queries.setdefault(call.op.cmd_ref or "", []).append(call)
    for cmd_id, rows in queries.items():
        candidates = [call for call in rows if _is_command_observation(call)] or rows
        orders = [call.op.order if call.op is not None else None for call in candidates]
        if len(candidates) > 1 and any(order is None for order in orders):
            failures.append(f"bridge command lineage unordered: {cmd_id}")
        last = max(range(len(candidates)), key=lambda index: (orders[index] or 0, index))
        run.command_observations[cmd_id] = candidates[last]
    for failure in failures:
        _add_problem(run.problems, failure)
    run.lineage_verified = (
        trusted and not failures and bool(run.calls)
        and all(call.op is not None and call.op.lineage_valid for call in run.calls)
    )


def _parallel_outcomes(run: _Run, tree_of: Callable[[_Call], Any]) -> dict[str, list[dict[str, Any]]]:
    """BR-F6、BR-F7：``{parent op_id: [parallel 內每個 submit 的終態]}``；清單的順序不具意義。

    ``tree_of`` 提供一列回應的內容（比較時是正規化並套用 ``ab_fields`` 遮罩後的樹）；屬於哪一種終態一律以原始回應
    判定，遮罩只影響收進來的值。終態是下列之一：有效觀測的五欄（以完整路徑為鍵）、``status_query_failed``、
    ``unobserved``（沒有任何查詢）、``submit_rejected``（被拒的 submit，終態就是 submit 回應本身）。
    """
    def error_code(call: _Call) -> dict[str, Any]:
        response = _usable_response(call)
        if response is None:
            return {"error_code": call.producer_error}
        tree = tree_of(call)
        if isinstance(tree, Mapping) and "error_code" in tree:
            return {"error_code": tree["error_code"]}
        return {} if "error_code" in response else {"error_code": None}  # 前者：這個欄位已被遮罩

    outcomes: dict[str, list[dict[str, Any]]] = {}
    for call in run.op_view:
        op = call.op
        if op is None or op.kind != _OP_SUBMIT or op.parent is None:
            continue
        observed = run.command_observations.get(op.cmd_origin) if op.cmd_origin is not None else None
        if op.cmd_origin is None:
            outcome = {"submit_rejected": True, **error_code(call), "rc": call.rc}
        elif observed is None:
            outcome = {"unobserved": True}
        elif _is_command_observation(observed):
            command = _nested(tree_of(observed), "command")
            outcome = {
                f"command.{name}": command[name]
                for name in _OUTCOME_FIELDS if isinstance(command, Mapping) and name in command
            }
        else:
            outcome = {"status_query_failed": True, **error_code(observed)}
        outcomes.setdefault(op.parent, []).append(outcome)
    return outcomes


def bridge_outcome_multisets(run_dir: Path) -> dict[str, list[dict[str, Any]]]:
    """BR-F7 對單一 bridge run 目錄的輸出（未正規化、未遮罩），供診斷與測試；與 ``diff_l15`` 用同一份關聯。

    命令關聯不成立時拋 ``HarnessError``，不回傳猜測的結果。
    """
    path = Path(run_dir).resolve()
    run = _Run(case_id=path.parent.parent.name, runner="bridge", path=path, report_root=path.parents[2])
    _parse_bridge_calls(run)
    if not run.lineage_verified:
        raise _harness("bridge 命令關聯不成立")
    return _parallel_outcomes(run, lambda call: call.response)


def _manifest_evidence(manifest: Mapping[str, Any], run: _Run) -> bool:
    """核對 manifest 宣告的來源檔；全部存在且雜湊相符才回傳 ``True``。

    回傳值不能由 ``run.problems`` 的筆數推得：同一則問題可能先由其他檢查記過。
    """
    found: list[str] = []
    _collect_manifest_evidence(manifest, run, found)
    for problem in found:
        _add_problem(run.problems, problem)
    return not found


def _collect_manifest_evidence(manifest: Mapping[str, Any], run: _Run, found: list[str]) -> None:
    evidence = manifest.get("evidence")
    if not isinstance(evidence, Mapping):
        found.append("invalid manifest evidence")
        return
    required_paths = {
        "wire": "wire.ndjson",
        "control": "control.ndjson",
        "correlation": "correlation.ndjson",
        "dut_stderr": "dut.stderr.log",
        "cli_log": "cli.ndjson",
        "wal_dir": "wal",
    }
    for key, expected_path in required_paths.items():
        if key not in evidence:
            found.append(f"missing manifest evidence: evidence.{key}")
            continue
        item = evidence[key]
        declared_path = item if key == "wal_dir" else item.get("path") if isinstance(item, Mapping) else None
        if declared_path != expected_path:
            found.append(f"invalid manifest path: evidence.{key}")
    for key, item in evidence.items():
        if key == "wal_dir":
            relative = _safe_relative(item)
            if relative is None:
                found.append("invalid manifest path: evidence.wal_dir")
            elif not (run.path / Path(*PurePosixPath(relative).parts)).is_dir():
                found.append(f"missing source file: {relative}")
            else:
                run.verified_sources.add(relative)
            continue
        if not isinstance(item, Mapping):
            found.append(f"invalid manifest evidence: {key}")
            continue
        relative = _safe_relative(item.get("path"))
        if relative is None:
            found.append(f"invalid manifest path: evidence.{key}.path")
            continue
        run.declared_sources.add(relative)
        candidate = run.path / Path(*PurePosixPath(relative).parts)
        if not candidate.is_file():
            found.append(f"missing source file: {relative}")
            continue
        expected = item.get("sha256")
        try:
            actual = sha256_file(candidate)
        except OSError:
            found.append(f"unreadable source file: {relative}")
            continue
        if not _valid_sha256(expected) or actual != expected:
            found.append(f"source hash mismatch: {relative}")
        else:
            run.verified_sources.add(relative)


def _comparison_integrity(comparison: Mapping[str, Any], run: _Run) -> None:
    integrity = comparison.get("integrity")
    if not isinstance(integrity, Mapping):
        _add_problem(run.problems, "invalid comparison integrity")
        return
    wire_sha = integrity.get("wire_sha256")
    expected_wire_sha = integrity.get("wire_sha256_expected")
    if not _valid_sha256(wire_sha):
        _add_problem(run.problems, "invalid comparison integrity: wire_sha256")
    if not _valid_sha256(expected_wire_sha):
        _add_problem(run.problems, "invalid comparison integrity: wire_sha256_expected")
    elif wire_sha != expected_wire_sha:
        _add_problem(run.problems, "comparison integrity mismatch: wire_sha256")
    wire_path = run.path / "wire.ndjson"
    if wire_path.is_file():
        try:
            actual_wire_sha = sha256_file(wire_path)
        except OSError:
            actual_wire_sha = ""
            _add_problem(run.problems, "unreadable source file: wire.ndjson")
        if actual_wire_sha and (wire_sha != actual_wire_sha or expected_wire_sha != actual_wire_sha):
            _add_problem(run.problems, "comparison integrity mismatch: wire_sha256")
    wal_files = integrity.get("wal_files")
    if not isinstance(wal_files, list) or not all(isinstance(item, str) and item for item in wal_files):
        _add_problem(run.problems, "invalid comparison integrity: wal_files")
    else:
        for item in wal_files:
            relative = _safe_relative(item)
            if relative is None:
                _add_problem(run.problems, "invalid comparison integrity: wal_files")
                continue
            if not relative.startswith("wal/"):
                relative = f"wal/{relative}"
            if not (run.path / Path(*PurePosixPath(relative).parts)).is_file():
                _add_problem(run.problems, f"missing source file: {relative}")
    wal_records = integrity.get("wal_records")
    if not isinstance(wal_records, int) or isinstance(wal_records, bool) or wal_records < 0:
        _add_problem(run.problems, "invalid comparison integrity: wal_records")
    reported_problems = integrity.get("problems")
    if not isinstance(reported_problems, list):
        _add_problem(run.problems, "invalid comparison integrity: problems")
    elif reported_problems:
        _add_problem(run.problems, "comparison reports integrity problems")


def _load_bridge_comparison(run: _Run, comparison: Mapping[str, Any], *, verdict_only: bool) -> None:
    """讀 ``comparison.json``：verdict、FAIL 線索與 invariants。wire／WAL 完整性只在 FULL 案核對（DP-9）。"""
    run.verdict_ref = run.ref(_BRIDGE_COMPARISON)
    if comparison.get("schema_version") != "comparison.v1":
        _add_problem(run.problems, "invalid comparison schema_version")
    if not verdict_only:
        _comparison_integrity(comparison, run)
    verdict = comparison.get("verdict")
    run.verdict = verdict if isinstance(verdict, str) else None
    reasons = comparison.get("reasons")
    if isinstance(reasons, list):
        run.reason = "; ".join(reason for reason in reasons if isinstance(reason, str))
    if verdict == _INSUFFICIENT:
        _add_problem(run.problems, f"invalid comparison verdict: {_INSUFFICIENT}")
    elif not isinstance(verdict, str) or verdict not in _VALID_VERDICTS:
        _add_problem(run.problems, f"invalid comparison verdict: {verdict!r}")
    elif verdict == "FAIL":
        run.failure_ref = run.verdict_ref
        run.failure_reason = run.reason
        run.failure_records.append({
            "source_ref": run.verdict_ref,
            "reason": run.failure_reason or "bridge comparison verdict FAIL",
            "verified": False,
        })
    if not isinstance(comparison.get("invariants"), list):
        _add_problem(run.problems, "invalid comparison invariants")
    else:
        for index, invariant in enumerate(comparison["invariants"]):
            if not isinstance(invariant, Mapping):
                _add_problem(run.problems, f"invalid comparison invariant: {index}")
                continue
            invariant_id = invariant.get("id")
            invariant_verdict = invariant.get("verdict")
            if not _nonempty_string(invariant_id) or not isinstance(invariant_verdict, str) or invariant_verdict not in _VALID_VERDICTS:
                _add_problem(run.problems, f"invalid comparison invariant: {index}")
                if invariant_verdict == "FAIL":
                    run.unverified_invariant_failures.append({
                        "id": invariant_id,
                        "source_ref": run.ref("comparison.json", f"#/invariants/{index}"),
                        "reason": "invariant FAIL has a missing or invalid id",
                    })
                continue
            run.invariants.append({"id": invariant_id, "result": invariant_verdict})
            if invariant_verdict == "FAIL":
                run.invariant_failures.append({
                    "id": invariant_id,
                    "source_ref": run.ref("comparison.json", f"#/invariants/{index}"),
                    "reason": f"invariant {invariant_id} FAIL",
                })


@dataclass(frozen=True)
class _FunctestJudgement:
    """逐案 ``func-test-report.json`` 對一個 run 的判定。

    ``verdict`` 是報告寫的 PASS／FAIL（其他值與缺漏為 ``None``）；``reason`` 為空字串才表示它可核對。
    """

    verdict: str | None
    reason: str
    gate_eligible: bool = False


def _functest_judgement(run: _Run, evidence_verified: bool) -> _FunctestJudgement:
    """BR-A1、DP-9：以共用規則（``functest_evidence``）核對本 run 的 result；PASS 與 FAIL 用同一套條件。

    ``evidence_verified``：manifest（含 ``run_id``）、``bridge-manifest.json`` 與來源檔都在且雜湊相符、bridge 乾淨關閉、
    BR-R2 與 BR-I1 通過。
    """
    case_dir = run.path.parent.parent
    index, result, reason = _functest_evidence.result_for_run(
        _functest_evidence.json_object(case_dir / _functest_evidence.REPORT_NAME), run.run_index,
    )
    if result is None:
        return _FunctestJudgement(None, reason or "no result for this run")
    relative = case_dir.relative_to(run.report_root).as_posix()
    run.report_ref = f"{relative}/{_functest_evidence.REPORT_NAME}#/results/{index}"
    verdict = result.get("verdict")
    if not isinstance(verdict, str) or verdict not in _VALID_VERDICTS:
        return _FunctestJudgement(None, "result verdict is neither PASS nor FAIL")
    if not _functest_evidence.result_run_is_verifiable(
        run.report_root, run.case_id, result, run_directories={run.run_index: run.path},
    ):
        return _FunctestJudgement(verdict, "result does not match this run")
    if not evidence_verified:
        return _FunctestJudgement(verdict, "run evidence is not verified")
    return _FunctestJudgement(verdict, "", result.get("gate_eligible") is True)


def _judge_bridge_run(
    run: _Run, report: _FunctestJudgement, *, comparison_present: bool, verdict_only: bool,
) -> None:
    """BR-A1／A2、DP-9：由報告與比較檔決定本 run 的 verdict、FAIL 來源與證據是否足夠。

    - 可核對 FAIL：不論有沒有比較檔都是本側的 FAIL，比較檔的內容（PASS、壞檔、身分不符）都不得推翻它。FULL 案的
      比較檔也是 FAIL 時，兩筆各自核對：比較檔那筆也已核實才去重（只留比較檔）；它的 case／run 身分不符時，報告那筆
      照樣成立，比較檔那筆留作未核實的線索。
    - PASS：報告必須是可核對的 PASS。FULL 另須比較檔為 PASS；VERDICT_ONLY 另須 ``gate_eligible`` 為真，
      比較檔可以不存在，存在時必須是 PASS。
    - 其他：``bridge verdict evidence insufficient``，本側 integrity=false。FULL 的比較檔 FAIL 不因此消失（照舊由
      比較檔歸類）；FAIL 線索一律留在 ``unverified_failures``，不靜默丟掉。
    """
    comparison_verdict = run.verdict
    insufficient = report.reason
    comparison_fail = comparison_verdict == "FAIL" and not verdict_only
    if report.verdict == "FAIL" and not (comparison_fail and (insufficient or run.failure_verified)):
        # 走到這裡而 ``comparison_fail`` 為真時，比較檔的 FAIL 必為未核實。
        comparison_clues = run.failure_records if comparison_fail else []
        run.report_fail_verified = not insufficient
        run.verdict = "FAIL"
        run.verdict_ref = run.failure_ref = run.report_ref
        run.reason = run.failure_reason = "func-test report verdict FAIL"
        run.failure_records = [{
            "source_ref": run.report_ref, "reason": run.failure_reason, "verified": run.report_fail_verified,
        }, *comparison_clues]
        run.report_only_fail = run.report_fail_verified and not comparison_present
    elif not insufficient and report.verdict == "PASS":
        if comparison_present and comparison_verdict != "PASS":
            insufficient = "report is PASS but the comparison is not"
        elif verdict_only and not report.gate_eligible:
            insufficient = "PASS is not gate eligible"
        elif verdict_only:
            run.verdict = "PASS"
            run.verdict_ref = run.verdict_ref or run.report_ref
    if not comparison_present and not verdict_only and not run.report_only_fail:
        _add_problem(run.problems, f"missing source file: {_BRIDGE_COMPARISON}")
    if not insufficient:
        return
    _add_problem(run.problems, f"bridge verdict evidence insufficient: {insufficient}")
    if verdict_only:
        # VERDICT_ONLY 的判定來源是報告：比較檔的 FAIL 只留作未核實的線索。
        for failure in run.failure_records:
            failure["verified"] = False
    if run.verdict != "FAIL" or verdict_only:
        run.verdict = _INSUFFICIENT


def _load_bridge_run(run: _Run, *, verdict_only: bool = False) -> None:
    run.verdict_only = verdict_only
    comparison_path = run.path / _BRIDGE_COMPARISON
    comparison_present = comparison_path.exists() or comparison_path.is_symlink()
    evidence_verified = _ensure_required_files(run, _BRIDGE_FILES)
    manifest = _json_object(run.path / "manifest.json", run, "manifest.json")
    comparison = _json_object(comparison_path, run, _BRIDGE_COMPARISON) if comparison_present else None
    bridge_manifest = _json_object(run.path / "bridge-manifest.json", run, "bridge-manifest.json")

    if manifest is None:
        evidence_verified = False
    else:
        if manifest.get("schema_version") != "l15-manifest.v1":
            _add_problem(run.problems, "invalid manifest schema_version")
            evidence_verified = False
        run.artifacts = _bridge_artifacts(manifest)
        _load_bridge_release_manifest(run, manifest)
        run.identity_verified = _check_bridge_identity(run, manifest)
        sources_verified = _manifest_evidence(manifest, run)
        evidence_verified = (
            evidence_verified and run.identity_verified and sources_verified and _nonempty_string(manifest.get("run_id"))
        )
        try:
            bridge_hash = sha256_file(run.path / "bridge-manifest.json")
        except OSError:
            evidence_verified = False  # 缺檔或讀不到：上面已記問題
        else:
            if bridge_hash != manifest.get("bridge_manifest_sha256"):
                _add_problem(run.problems, "source hash mismatch: bridge-manifest.json")
                evidence_verified = False

    if comparison is not None:
        _load_bridge_comparison(run, comparison, verdict_only=verdict_only)

    if bridge_manifest is None:
        evidence_verified = False
    else:
        if bridge_manifest.get("closed_cleanly") is not True:
            _add_problem(run.problems, "bridge not closed cleanly: bridge-manifest.json.closed_cleanly")
            _add_problem(run.problems, "runner incomplete: bridge")
            evidence_verified = False
        if bridge_manifest.get("failure") is not None:
            _add_problem(run.problems, "bridge failure: bridge-manifest.json.failure")
            _add_problem(run.problems, "bridge-manifest.failure")
            _add_problem(run.problems, "runner incomplete: bridge")
            evidence_verified = False

    _parse_bridge_calls(run)
    report = _functest_judgement(run, evidence_verified)
    # 沒有比較檔時，case／run 身分改由報告的共用核對承擔；報告不足以判定時維持「身分不可用」，呼叫差異不得核實
    # （中途結束的 run 呼叫數本來就少，不能當成已核實的產品差異）。
    if manifest is not None and (comparison is not None or (not comparison_present and not report.reason)):
        manifest_run = manifest.get("run_id")
        identity_ok = (
            re.fullmatch(r"(?:0|[1-9][0-9]*)", run.run_index, re.ASCII) is not None
            and manifest.get("case_id") == run.case_id
            and _nonempty_string(manifest_run)
            and (comparison is None or (
                comparison.get("case_id") == run.case_id and comparison.get("run_id") == manifest_run
            ))
        )
        if not identity_ok:
            _add_problem(run.problems, "bridge case/run identity mismatch")
        run.case_identity_verified = identity_ok
        run.failure_verified = run.identity_verified and run.case_identity_verified
        for failure in run.failure_records:
            failure["verified"] = run.failure_verified
    else:
        _add_problem(run.problems, "bridge case/run identity unavailable")
    _judge_bridge_run(run, report, comparison_present=comparison_present, verdict_only=verdict_only)


def _source_file_map(run: _Run, envelope: Mapping[str, Any]) -> dict[str, str]:
    rows = envelope.get("source_files")
    if not isinstance(rows, list):
        _add_problem(run.problems, "invalid source_files")
        return {}
    hashes: dict[str, str] = {}
    for index, row in enumerate(rows):
        if not isinstance(row, Mapping):
            _add_problem(run.problems, f"invalid source_files[{index}]")
            continue
        relative = _safe_relative(row.get("path"))
        digest = row.get("sha256")
        if relative is None:
            _add_problem(run.problems, f"invalid source file path: source_files[{index}]")
            continue
        if not _valid_sha256(digest):
            _add_problem(run.problems, f"missing source hash: {relative}")
            continue
        if relative in hashes:
            _add_problem(run.problems, f"duplicate source file: {relative}")
            continue
        hashes[relative] = digest
        candidate = run.path / Path(*PurePosixPath(relative).parts)
        try:
            candidate.resolve().relative_to(run.path.resolve())
        except (OSError, ValueError):
            _add_problem(run.problems, f"invalid source file path: {relative}")
            continue
        if not candidate.is_file():
            _add_problem(run.problems, f"missing source file: {relative}")
            continue
        try:
            if sha256_file(candidate) != digest:
                _add_problem(run.problems, f"source hash mismatch: {relative}")
            else:
                run.verified_sources.add(relative)
        except OSError:
            _add_problem(run.problems, f"unreadable source file: {relative}")
    for relative in _RUNNER_FILES[run.runner]:
        if relative not in hashes:
            _add_problem(run.problems, f"missing source file: {relative}")
        candidate = run.path / Path(*PurePosixPath(relative).parts)
        if not candidate.is_file():
            _add_problem(run.problems, f"missing source file: {relative}")
    return hashes


def _release_identity(run: _Run, release: Mapping[str, Any], digest: str) -> bool:
    cli = _nested(release, "components", "cli")
    daemon = _nested(release, "components", "daemon")
    implementation = _nested(run.artifacts, "daemon", "implementation")
    expected = {
        "cli.sha256": _nested(cli, "sha256"),
        "daemon.implementation": _nested(daemon, "implementation"),
        "release_manifest_sha256": digest,
    }
    if implementation == "python":
        expected["daemon.tree_sha256"] = _nested(daemon, "package", "tree_sha256")
    elif implementation == "rust":
        expected["daemon.sha256"] = _nested(daemon, "launcher", "sha256")
    else:
        _add_problem(run.problems, "missing artifact identity: artifacts.daemon.implementation")
        return False
    valid = True
    for dotted, source_value in expected.items():
        envelope_value = _nested(run.artifacts, *dotted.split("."))
        if dotted == "daemon.implementation":
            values_valid = isinstance(source_value, str) and isinstance(envelope_value, str)
        else:
            values_valid = _valid_sha256(source_value) and _valid_sha256(envelope_value)
        if not values_valid or source_value != envelope_value:
            _add_problem(run.problems, f"artifact identity mismatch: artifacts.{dotted}")
            valid = False
    return valid


def _source_ref_path(report_root: Path, source_ref: str) -> tuple[Path | None, int | None]:
    path_text, marker, suffix = source_ref.partition("#")
    relative = _safe_relative(path_text)
    if relative is None:
        return None, None
    line_number: int | None = None
    if marker:
        match = re.fullmatch(r"L([1-9][0-9]*)", suffix)
        if match is None:
            return None, None
        line_number = int(match.group(1))
    candidate = report_root / Path(*PurePosixPath(relative).parts)
    try:
        candidate.resolve().relative_to(report_root.resolve())
    except (OSError, ValueError):
        return None, None
    if not candidate.is_file():
        return None, None
    if line_number is not None:
        try:
            lines = _read_bytes(candidate).split(b"\n")
        except OSError:
            return None, None
        if line_number > len(lines) or not lines[line_number - 1].strip():
            return None, None
    return candidate, line_number


def _validate_cli_source_line(
    run: _Run,
    source_ref: Any,
    index: int,
    expected_line: int,
    raw_rows: Mapping[int, dict[str, Any]],
) -> None:
    """只核對 envelope 引用，不以讀取視圖選擇比較列。"""
    if not isinstance(source_ref, str):
        _add_problem(run.problems, f"missing required observation: cli_observations[{index}].source_ref")
        return
    source_path, line_number = _source_ref_path(run.report_root, source_ref)
    if source_path is None:
        _add_problem(run.problems, f"invalid source_ref: cli_observations[{index}].source_ref")
        return
    if line_number is None:
        _add_problem(run.problems, f"invalid source_ref: cli_observations[{index}].source_ref")
        return
    try:
        relative = source_path.relative_to(run.path).as_posix()
    except ValueError:
        _add_problem(run.problems, f"invalid source_ref: cli_observations[{index}].source_ref")
        return
    if relative != "source/cli-observations.ndjson":
        _add_problem(run.problems, f"invalid source_ref: cli_observations[{index}].source_ref")
        return
    row = raw_rows.get(line_number)
    if row is None:
        _add_problem(run.problems, f"invalid source_ref: cli_observations[{index}].source_ref")
        return
    if line_number != expected_line or row.get("call_index") != index:
        _add_problem(run.problems, f"source observation index mismatch: {relative}#L{line_number}")


def _raw_row_kind(row: Mapping[str, Any] | None) -> str:
    """原始觀測列的種類（design-newwork §3.5、§7.2 第 3 點）。

    - ``error``：帶 ``error`` 鍵（harness 沒能啟動 CLI，T-3）；
    - ``timeout``：恰為 ``{argv, call_index, rc:null, stdout:null, timeout:true}``（T-1）；
    - ``timeout_malformed``：帶 ``timeout`` 但不符 T-1 形狀（T-4）；
    - ``normal``：其他（照既有規則檢查）。
    """
    if row is None:
        return "normal"
    if "error" in row:
        return "error"
    if "timeout" in row:
        legal = (
            set(row) == _TIMEOUT_ROW_KEYS
            and row.get("timeout") is True
            and row.get("rc") is None
            and row.get("stdout") is None
        )
        return "timeout" if legal else "timeout_malformed"
    return "normal"


def _error_label(value: Any) -> str:
    """T-3 的 ``<type>``：只收例外型別名稱樣式的字串（§7.2 只記型別名），其他值不帶進報告。"""
    if isinstance(value, str) and _ERROR_LABEL_RE.fullmatch(value):
        return value
    return "<withheld>"


def _parse_runner_calls(run: _Run, envelope: Mapping[str, Any], *, verdict_only: bool = False) -> None:
    observations = envelope.get("cli_observations")
    raw_relative = "source/cli-observations.ndjson"
    raw_path = run.path / raw_relative
    raw_rows_list = _read_ndjson(raw_path, run, raw_relative)
    raw_rows = {line: row for line, row in raw_rows_list}
    try:
        raw_bytes = _read_bytes(raw_path)
    except OSError:
        raw_bytes = b""
    raw_line_count = _ndjson_line_count(raw_bytes)
    observations_valid = isinstance(observations, list)
    if not isinstance(observations, list):
        _add_problem(run.problems, "missing required observation: cli_observations")
        observations = []
    # V-1／V-2：任何一筆 envelope 觀測或原始列都算「有觀測」。
    run.verdict_only = verdict_only
    run.observations_present = bool(observations) or bool(raw_bytes)
    verdict_only_empty = (
        verdict_only
        and observations_valid
        and not run.observations_present
        and raw_path.is_file()
        and raw_relative in run.verified_sources
    )
    if not observations and not verdict_only_empty:
        _add_problem(run.problems, "missing required observation: cli_observations[0]")
    if len(observations) != raw_line_count:
        _add_problem(run.problems, "source observation count mismatch: source/cli-observations.ndjson")
    for index, observation in enumerate(observations):
        if not isinstance(observation, Mapping):
            _add_problem(run.problems, f"missing required observation: cli_observations[{index}]")
            continue
        expected_raw = raw_rows.get(index + 1)
        if expected_raw is None:
            _add_problem(run.problems, f"source observation missing: {raw_relative}#L{index + 1}")
            continue
        for field_name in ("argv", "rc", "stdout"):
            if field_name in observation and expected_raw.get(field_name) != observation[field_name]:
                _add_problem(run.problems, f"source observation mismatch: cli_observations[{index}].{field_name}")
        self_argv = observation.get("argv")
        self_rc = observation.get("rc")
        self_stdout = observation.get("stdout")
        self_argv_valid = (
            isinstance(self_argv, list)
            and all(isinstance(token, str) for token in self_argv)
            and bool(self_argv)
            and _has_logical_command(self_argv)
        )
        if not self_argv_valid:
            _add_problem(run.problems, f"missing required observation: cli_observations[{index}].argv")
        raw_kind = _raw_row_kind(expected_raw)
        if raw_kind == "error":
            # T-3：錯誤列的 rc／stdout 本來就是 null，問題由原始列記 cli observation error。
            continue
        if raw_kind == "timeout":
            # T-1：對應合法逾時列時，envelope 也必須帶 rc 與 stdout，且兩者都是 null。
            for field_name, value in (("rc", self_rc), ("stdout", self_stdout)):
                if field_name not in observation or value is not None:
                    _add_problem(run.problems, f"missing required observation: cli_observations[{index}].{field_name}")
            continue
        if not isinstance(self_rc, int) or isinstance(self_rc, bool):
            _add_problem(run.problems, f"missing required observation: cli_observations[{index}].rc")
        if not isinstance(self_stdout, str):
            _add_problem(run.problems, f"missing required observation: cli_observations[{index}].stdout")

    for line_number in range(1, raw_line_count + 1):
        index = line_number - 1
        source_ref = run.ref(raw_relative, f"#L{line_number}")
        observation = observations[index] if index < len(observations) else None
        row = raw_rows.get(line_number)
        if row is None:
            run.calls.append(_Call(
                argv=[], rc=None, stdout=None, response_valid=False,
                source_ref=source_ref, source_verified=False,
            ))
            continue
        if isinstance(observation, Mapping):
            _validate_cli_source_line(
                run,
                observation.get("source_ref"),
                index,
                index + 1,
                raw_rows,
            )
        argv = row.get("argv")
        rc = row.get("rc")
        stdout = row.get("stdout")
        call_index = row.get("call_index")
        raw_kind = _raw_row_kind(row)
        timed_out = raw_kind == "timeout"
        argv_valid = isinstance(argv, list) and all(isinstance(token, str) for token in argv)
        argv_valid = argv_valid and bool(argv) and _has_logical_command(argv)
        # T-1：合法逾時列的 rc 與 stdout 為 null，仍是合法觀測。
        rc_valid = timed_out or (isinstance(rc, int) and not isinstance(rc, bool))
        stdout_valid = timed_out or isinstance(stdout, str)
        index_valid = call_index == line_number - 1 and not isinstance(call_index, bool)
        if not index_valid:
            _add_problem(run.problems, f"source observation index mismatch: {raw_relative}#L{line_number}")
        if not argv_valid:
            _add_problem(run.problems, f"missing required observation: source cli_observations[{index}].argv")
        if raw_kind == "error":
            # T-3：harness 沒能啟動 CLI，不是產品行為；只記型別名（§7.2），判 INFRA。
            _add_problem(run.problems, f"cli observation error: {_error_label(row.get('error'))}")
        else:
            if not rc_valid:
                _add_problem(run.problems, f"missing required observation: source cli_observations[{index}].rc")
            if not stdout_valid:
                _add_problem(run.problems, f"missing required observation: source cli_observations[{index}].stdout")
        if raw_kind == "timeout_malformed":
            # T-4：不符 T-1 形狀的逾時列不是合法觀測（rc 或 stdout 非 null、帶多餘鍵、timeout 不是 true）。
            _add_problem(run.problems, f"missing required observation: source cli_observations[{index}].timeout")
        if not isinstance(observation, Mapping):
            _add_problem(run.problems, f"missing required observation: cli_observations[{index}]")
        elif observation.get("source_ref") != source_ref:
            _add_problem(run.problems, f"source observation index mismatch: {raw_relative}#L{line_number}")
        row_verified = (
            raw_relative in run.verified_sources
            and line_number not in run.invalid_ndjson_lines.get(raw_relative, set())
            and index_valid and argv_valid and rc_valid and stdout_valid
            and raw_kind in {"normal", "timeout"}
        )
        if row_verified:
            run.verified_cli_lines.add(source_ref)
        response, response_valid = _parse_stdout(run, stdout, source_ref)
        run.calls.append(_Call(
            argv=list(argv) if argv_valid else [],
            rc=rc if rc_valid and not timed_out else None,
            stdout=stdout if isinstance(stdout, str) else None,
            response=response,
            response_valid=response_valid,
            source_ref=source_ref,
            source_verified=row_verified,
            timed_out=timed_out,
        ))
    raw_indices = [row.get("call_index") for _line, row in raw_rows_list]
    run.cli_collection_verified = (
        raw_path.is_file()
        and raw_relative in run.verified_sources
        and raw_relative not in run.invalid_ndjson_sources
        and bool(raw_bytes)
        and raw_bytes.endswith(b"\n")
        and raw_line_count == len(raw_rows_list)
        and raw_indices == list(range(len(raw_rows_list)))
        and bool(raw_rows_list)
        and all(call.source_verified for call in run.calls)
    )
    run.instance_roots = _instance_roots(run)


def _instance_roots(run: _Run) -> tuple[str, ...]:
    """從本 run 的 endpoint 與 status 路徑擷取實例根目錄。"""
    roots: set[str] = set()
    for call in run.calls:
        argv = call.argv
        endpoint_values: list[str] = []
        for index, token in enumerate(argv[:-1]):
            if token in _ENDPOINT_PATH_FLAGS:
                endpoint_values.append(argv[index + 1])
            else:
                endpoint_values.extend(
                    token.partition("=")[2]
                    for flag in _ENDPOINT_PATH_FLAGS
                    if token.startswith(f"{flag}=")
                )
        for raw_endpoint in endpoint_values:
            endpoint = raw_endpoint.replace("\\", "/")
            parts = PurePosixPath(endpoint).parts
            if len(parts) >= 3 and parts[-2:] == ("run", "serialwrapd.sock"):
                root = str(PurePosixPath(*parts[:-2]))
                if root and root != ".":
                    roots.add(root)
        if not isinstance(call.response, Mapping):
            continue
        wal = call.response.get("wal")
        wal_dir = wal.get("wal_dir") if isinstance(wal, Mapping) else None
        if isinstance(wal_dir, str):
            normalized = wal_dir.replace("\\", "/")
            parts = PurePosixPath(normalized).parts
            if parts and parts[-1] == "wal":
                root = str(PurePosixPath(*parts[:-1]))
                if root and root != ".":
                    roots.add(root)
        mirror = call.response.get("mirror_path")
        if isinstance(mirror, str):
            parts = PurePosixPath(mirror.replace("\\", "/")).parts
            if len(parts) >= 2 and parts[-2] == "wal":
                root = str(PurePosixPath(*parts[:-2]))
                if root and root != ".":
                    roots.add(root)
    return tuple(sorted(roots, key=lambda root: (-len(root), root)))


def _root_path_valid(path: Any, report_root: Path) -> bool:
    """N1a-4：宣告根必須是絕對、已正規化、不含 ``..``、不以分隔符結尾，且不在拒收清單內。

    只做字串判斷，不碰檔案系統，也不用 ``Path``／``os.path`` 的平台語意（比較器可在任一平台判讀另一平台的報告）。
    POSIX 與 Windows 磁碟機路徑（``C:\\...``、``C:/...``）都接受；其餘（相對路徑、UNC 等）一律拒收。
    """
    if not isinstance(path, str) or not path or "\x00" in path:
        return False
    windows = _WINDOWS_ROOT_RE.match(path) is not None
    if windows:
        parts = re.split(r"[\\/]", path[3:])
        # 磁碟機根與單一路徑段（例如 ``C:\Temp``）過寬，與 POSIX 的「只有 1 個路徑段」同理。
        if len(parts) < 2 or any(part in {"", ".", ".."} for part in parts):
            return False
        normalized = path.replace("\\", "/").casefold()
        report = str(report_root).replace("\\", "/").casefold()
    elif path.startswith("/"):
        if path in _ROOT_FORBIDDEN or "\\" in path or str(PurePosixPath(path)) != path:
            return False
        parts = path[1:].split("/")
        if len(parts) < 2 or any(part in {"", ".", ".."} for part in parts):
            return False
        normalized = path
        report = str(report_root).replace("\\", "/")
    else:
        return False
    # 是該側 report dir 的祖先或等於它：替換會吃掉報告本身的路徑。
    return not (report == normalized or report.startswith(normalized + "/"))


def _load_instance_roots(run: _Run) -> None:
    """讀 ``source/instance-roots.json``（N1a-1～N1a-4）；只採用已通過雜湊核對的檔案（fail closed）。

    缺少或雜湊不符的問題已由 ``_source_file_map``／``_ensure_required_files`` 記錄，這裡只讓本側維持「未知」
    （``roots_known`` 為假）。文件本身的 schema 不合法也記為未知。已知側保留每個項目的 label、path 與合法與否
    （包括不合法的項目），N1a-12 以此判斷哪些根可信、哪些字面值不可信。
    """
    if run.runner not in _ROOTS_RUNNERS:
        return
    if _ROOTS_RELATIVE not in run.verified_sources:
        return
    document = _json_object(run.path / _ROOTS_RELATIVE, run, _ROOTS_RELATIVE)
    if document is None:
        return
    roots = document.get("roots")
    if (
        set(document) != {"schema_version", "roots"}
        or document.get("schema_version") != _ROOTS_SCHEMA
        or not isinstance(roots, list)
    ):
        _add_problem(run.problems, f"invalid instance roots document: {_ROOTS_RELATIVE}")
        return
    entries: list[_RootEntry] = []
    labels: set[str] = set()
    seen_labels: set[str] = set()
    seen_paths: set[str] = set()
    for index, entry in enumerate(roots):
        label = entry.get("label") if isinstance(entry, Mapping) else None
        path = entry.get("path") if isinstance(entry, Mapping) else None
        label_ok = isinstance(label, str) and _ROOT_LABEL_RE.fullmatch(label) is not None
        if isinstance(label, str):
            labels.add(label)
        # 問題字串只放通過正規式的 label；否則用位置，避免把檔案內容原樣帶進報告。
        shown = label if label_ok else f"roots[{index}]"
        path_key = _root_key(path) if isinstance(path, str) else None
        format_ok = (
            isinstance(entry, Mapping)
            and set(entry) == {"label", "path"}
            and label_ok
            and _root_path_valid(path, run.report_root)
        )
        entries.append(_RootEntry(
            label if isinstance(label, str) else None,
            path if isinstance(path, str) else None,
            format_ok,
        ))
        if not format_ok or label in seen_labels or path_key in seen_paths:
            _add_problem(run.problems, f"instance root invalid: {shown}")
            continue
        seen_labels.add(label)
        seen_paths.add(path_key)
    run.root_entries = tuple(entries)
    run.declared_labels = frozenset(labels)
    run.roots_known = True


def _load_l1_report(run: _Run) -> None:
    relative = "source/l1-results.json"
    document = _json_object(run.path / relative, run, relative)
    if document is None:
        return
    run.l1_document = document
    if document.get("schema_version") != 2 or document.get("format") != "l1-results.v1":
        _add_problem(run.problems, f"invalid runner source: {relative}")
    else:
        run.l1_report_valid = True


def _load_runner_invariants(run: _Run, envelope: Mapping[str, Any] | None) -> None:
    """獨立保全原始 invariant；envelope 僅作一致性核對。"""
    source = _json_object(run.path / "source/invariant-evidence.json", run, "source/invariant-evidence.json")
    source_items = source.get("invariants") if source is not None else None
    normalized_source: list[dict[str, str]] = []
    if not isinstance(source_items, list):
        if source is not None:
            _add_problem(run.problems, "invalid invariant evidence")
    else:
        if source.get("schema_version") != "stage3-invariant-evidence.v1":
            _add_problem(run.problems, "invalid invariant evidence schema_version")
        for index, item in enumerate(source_items):
            if not isinstance(item, Mapping):
                _add_problem(run.problems, f"invalid invariant evidence item: {index}")
                continue
            invariant_id = item.get("id")
            result = item.get("result")
            if not _nonempty_string(invariant_id) or not isinstance(result, str) or result not in _VALID_VERDICTS:
                _add_problem(run.problems, f"invalid invariant evidence item: {index}")
                if result == "FAIL":
                    run.unverified_invariant_failures.append({
                        "id": invariant_id,
                        "source_ref": run.ref("source/invariant-evidence.json", f"#/invariants/{index}"),
                        "reason": "invariant FAIL has a missing or invalid id",
                    })
                continue
            normalized_source.append({"id": invariant_id, "result": result})
            if result == "FAIL":
                run.invariant_failures.append({
                    "id": invariant_id,
                    "source_ref": run.ref("source/invariant-evidence.json", f"#/invariants/{index}"),
                    "reason": f"invariant {invariant_id} FAIL",
                })
    run.invariants = normalized_source

    if envelope is None:
        return
    envelope_items = envelope.get("invariants")
    if not isinstance(envelope_items, list):
        _add_problem(run.problems, "invalid runner invariants")
        return
    normalized_envelope: list[dict[str, str]] = []
    for index, item in enumerate(envelope_items):
        if not isinstance(item, Mapping):
            _add_problem(run.problems, f"invalid runner invariant: {index}")
            continue
        invariant_id = item.get("id")
        result = item.get("result")
        if not _nonempty_string(invariant_id) or not isinstance(result, str) or result not in _VALID_VERDICTS:
            _add_problem(run.problems, f"invalid runner invariant: {index}")
            if result == "FAIL":
                run.unverified_invariant_failures.append({
                    "id": invariant_id,
                    "source_ref": run.ref("runner-observation.json", f"#/invariants/{index}"),
                    "reason": "envelope invariant FAIL has a missing or invalid id",
                })
            continue
        normalized_envelope.append({"id": invariant_id, "result": result})
        if result == "FAIL" and {"id": invariant_id, "result": result} not in normalized_source:
            run.unverified_invariant_failures.append({
                "id": invariant_id,
                "source_ref": run.ref("runner-observation.json", f"#/invariants/{index}"),
                "reason": f"invariant {invariant_id} FAIL is not corroborated by raw invariant evidence",
            })
    if normalized_source != normalized_envelope:
        _add_problem(run.problems, "invariant evidence mismatch")


def _load_runner_case_results(run: _Run, envelope: Mapping[str, Any]) -> None:
    case_identity_ok = (
        envelope.get("case_id") == run.case_id
        and envelope.get("runner") == run.runner
        and str(envelope.get("run_index")) == run.run_index
        and run.run_index.isascii()
        and run.run_index.isdecimal()
        and int(run.run_index) > 0
    )
    if not case_identity_ok:
        _add_problem(run.problems, "runner observation identity mismatch")

    case_map = envelope.get("case_map")
    case_map_ok = False
    if not isinstance(case_map, Mapping):
        _add_problem(run.problems, "invalid case_map")
    else:
        map_path = _safe_relative(case_map.get("path"))
        map_sha = case_map.get("sha256")
        if map_path is None or not _valid_sha256(map_sha):
            _add_problem(run.problems, "invalid case_map")
        else:
            run.case_map = {"path": map_path, "sha256": map_sha}
            case_map_ok = True

    rows = envelope.get("case_results")
    if not isinstance(rows, list):
        _add_problem(run.problems, "invalid case_results")
        rows = []
    if not rows:
        _add_problem(run.problems, "missing required observation: case_results")

    document = run.l1_document
    raw_results = document.get("results") if isinstance(document, Mapping) else None
    collected = document.get("collected") if isinstance(document, Mapping) else None
    if not isinstance(raw_results, list):
        _add_problem(run.problems, "invalid runner results: source/l1-results.json")
        raw_results = []
    if not isinstance(collected, list) or not all(isinstance(item, str) for item in collected):
        _add_problem(run.problems, "invalid runner collected: source/l1-results.json")
        collected = []

    mapped_indices: set[int] = set()
    verified_mapped_indices: set[int] = set()
    mapped_outcomes: dict[int, str] = {}
    executed_outcomes: list[str] = []
    for map_index, mapping in enumerate(rows):
        if not isinstance(mapping, Mapping):
            _add_problem(run.problems, f"invalid case_results[{map_index}]")
            continue
        nodeid = mapping.get("nodeid")
        source_ref = mapping.get("source_ref")
        if not _nonempty_string(nodeid) or not isinstance(source_ref, str):
            _add_problem(run.problems, f"invalid case_results[{map_index}]")
            continue
        match = re.fullmatch(
            re.escape(run.ref("source/l1-results.json")) + r"#results\[([0-9]+)\]",
            source_ref,
        )
        if match is None:
            _add_problem(run.problems, f"invalid case result source_ref: case_results[{map_index}]")
            continue
        result_index = int(match.group(1))
        if result_index >= len(raw_results):
            _add_problem(run.problems, f"missing case result: case_results[{map_index}]")
            continue
        if result_index in mapped_indices:
            _add_problem(run.problems, f"duplicate case result: case_results[{map_index}]")
            continue
        mapped_indices.add(result_index)
        raw_row = raw_results[result_index]
        if not isinstance(raw_row, Mapping):
            _add_problem(run.problems, f"invalid runner result: results[{result_index}]")
            continue
        if raw_row.get("nodeid") != nodeid:
            _add_problem(run.problems, f"case result nodeid mismatch: results[{result_index}]")
            continue
        if nodeid not in collected:
            _add_problem(run.problems, f"case result was not collected: results[{result_index}]")
            continue
        outcome = raw_row.get("outcome")
        if not isinstance(outcome, str):
            _add_problem(run.problems, f"invalid runner result outcome: results[{result_index}]")
            continue
        if outcome not in _VALID_RUNNER_OUTCOMES:
            _add_problem(run.problems, f"required case result not executed: {outcome}")
            continue
        verified_mapped_indices.add(result_index)
        mapped_outcomes[result_index] = outcome
        executed_outcomes.append(outcome)

    mapped_failed_indices: set[int] = set()
    for result_index, raw_row in enumerate(raw_results):
        if not isinstance(raw_row, Mapping) or raw_row.get("outcome") != "failed":
            continue
        if result_index in verified_mapped_indices:
            mapped_failed_indices.add(result_index)
        source_ref = run.ref("source/l1-results.json", f"#results[{result_index}]")
        verified = (
            result_index in verified_mapped_indices
            and case_identity_ok
            and case_map_ok
            and run.identity_verified
            and run.l1_report_valid
            and "source/l1-results.json" in run.verified_sources
        )
        reason = (
            run.reason if verified and run.reason
            else "原始 runner FAIL 尚未核實對應此 required case"
        )
        run.failure_records.append({"source_ref": source_ref, "reason": reason, "verified": verified})
    if run.failure_records:
        run.failure_ref = run.failure_records[0]["source_ref"]
        run.failure_reason = run.failure_records[0]["reason"]
        run.failure_verified = bool(run.failure_records[0]["verified"])

    if not executed_outcomes:
        _add_problem(run.problems, "required case has no executed result: source/l1-results.json")
        run.verdict = None
    else:
        raw_verdict = "FAIL" if "failed" in executed_outcomes else "PASS"
        envelope_verdict = envelope.get("verdict")
        if not isinstance(envelope_verdict, str) or envelope_verdict not in _VALID_VERDICTS:
            _add_problem(run.problems, f"invalid runner verdict: {envelope_verdict!r}")
        elif envelope_verdict != raw_verdict:
            _add_problem(run.problems, "runner result mismatch: verdict")
        run.verdict = raw_verdict
    run.case_identity_verified = bool(case_identity_ok and case_map_ok)
    if (
        run.identity_verified
        and run.case_identity_verified
        and run.l1_report_valid
        and "source/l1-results.json" in run.verified_sources
    ):
        run.verified_l1_result_indices = set(verified_mapped_indices)
        if run.verdict in {"PASS", "FAIL"}:
            wanted_outcome = "failed" if run.verdict == "FAIL" else "passed"
            result_index = next(
                (index for index, outcome in mapped_outcomes.items() if outcome == wanted_outcome),
                None,
            )
            if result_index is not None:
                run.verdict_ref = run.ref("source/l1-results.json", f"#results[{result_index}]")

    if envelope.get("verdict") == "FAIL" and not (
        case_identity_ok and case_map_ok and mapped_failed_indices
    ):
        run.failure_records.append({
            "source_ref": run.ref("runner-observation.json"),
            "reason": run.reason or "runner envelope verdict FAIL is not corroborated by raw L1 results",
            "verified": False,
        })


def _runner_completion(run: _Run, envelope: Mapping[str, Any]) -> None:
    completion = envelope.get("completion")
    if not isinstance(completion, Mapping):
        _add_problem(run.problems, f"runner incomplete: {run.runner}")
        completion = {}
    status = completion.get("status")
    finished = completion.get("finished")
    exit_code = completion.get("exit_code")
    if not isinstance(exit_code, int) or isinstance(exit_code, bool):
        _add_problem(run.problems, "missing required observation: completion.exit_code")
    elif exit_code != 0:
        _add_problem(run.problems, f"runner exit code nonzero: {run.runner}")
    if status != "completed" or finished is not True:
        _add_problem(run.problems, f"runner incomplete: {run.runner}")
    if run.l1_document is not None:
        if run.l1_document.get("finished") is not True:
            _add_problem(run.problems, f"runner incomplete: {run.runner}")
        source_exit = run.l1_document.get("exit_code")
        if not isinstance(source_exit, int) or isinstance(source_exit, bool):
            _add_problem(run.problems, "missing required observation: source/l1-results.json.exit_code")
        else:
            if source_exit != 0:
                _add_problem(run.problems, f"runner source exit code nonzero: {run.runner}")
            if isinstance(exit_code, int) and not isinstance(exit_code, bool) and source_exit != exit_code:
                _add_problem(run.problems, "runner exit code mismatch: source/l1-results.json")
    if run.runner == "rust-l1":
        provenance = run.l1_document.get("provenance") if run.l1_document is not None else None
        if not _valid_cargo_provenance(provenance, run.l1_document):
            _add_problem(run.problems, f"runner provenance mismatch: source/l1-results.json")


def _valid_cargo_provenance(provenance: Any, report: Mapping[str, Any] | None) -> bool:
    """驗證 cargo_l1_results._provenance() 真正輸出的欄位，不檢查虛構完成欄位。"""
    if not isinstance(provenance, Mapping) or report is None:
        return False
    if provenance.get("schema") != "cargo-l1-provenance.v1":
        return False
    platform = provenance.get("platform")
    if not isinstance(platform, str) or platform not in {"linux", "windows"} or platform != report.get("platform"):
        return False
    if provenance.get("build_target") is not None and not _nonempty_string(provenance.get("build_target")):
        return False
    git = provenance.get("git")
    if not isinstance(git, Mapping) or not isinstance(git.get("clean"), bool):
        return False
    if git.get("head") is not None and not isinstance(git.get("head"), str):
        return False
    end = git.get("end")
    if not isinstance(end, Mapping) or not isinstance(end.get("clean"), bool):
        return False
    if end.get("head") is not None and not isinstance(end.get("head"), str):
        return False
    toolchain = provenance.get("toolchain")
    if not isinstance(toolchain, Mapping) or not {"rustc_vv", "rustc_vv_sha256", "error"} <= set(toolchain):
        return False
    if toolchain.get("rustc_vv") is not None and not isinstance(toolchain.get("rustc_vv"), str):
        return False
    if toolchain.get("rustc_vv_sha256") is not None and not _valid_sha256(toolchain.get("rustc_vv_sha256")):
        return False
    if toolchain.get("error") is not None and not isinstance(toolchain.get("error"), str):
        return False
    rustflags = provenance.get("rustflags")
    env_names = ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS")
    if not isinstance(rustflags, Mapping):
        return False
    for name in env_names:
        value = rustflags.get(name)
        if not isinstance(value, Mapping) or not isinstance(value.get("set"), bool):
            return False
        digest = value.get("sha256")
        if digest is not None and not _valid_sha256(digest):
            return False
    executables = provenance.get("executables")
    if not isinstance(executables, list):
        return False
    for executable in executables:
        if not isinstance(executable, Mapping):
            return False
        if not all(_nonempty_string(executable.get(key)) for key in ("crate", "target", "path")):
            return False
        digest = executable.get("sha256")
        if digest is not None and not _valid_sha256(digest):
            return False
        nodeids = executable.get("nodeids")
        if not isinstance(nodeids, list) or not all(isinstance(nodeid, str) for nodeid in nodeids):
            return False
    return True


def _load_runner_run(run: _Run, *, verdict_only: bool = False) -> None:
    _ensure_required_files(run, ("runner-observation.json", *_RUNNER_FILES[run.runner]))
    envelope = _json_object(run.path / "runner-observation.json", run, "runner-observation.json")
    _load_l1_report(run)
    if envelope is None:
        _load_runner_invariants(run, None)
        _runner_completion(run, {})
        if run.l1_document is not None:
            raw_results = run.l1_document.get("results")
            if isinstance(raw_results, list):
                for index, item in enumerate(raw_results):
                    if isinstance(item, Mapping) and item.get("outcome") == "failed":
                        run.failure_records.append({
                            "source_ref": run.ref("source/l1-results.json", f"#results[{index}]"),
                            "reason": "原始 runner FAIL 尚未核實對應此 required case",
                            "verified": False,
                        })
        return
    if envelope.get("schema_version") != "stage3-runner-observation.v1":
        _add_problem(run.problems, "invalid runner observation schema_version")
    run.verdict_ref = run.ref("source/l1-results.json")
    reason = envelope.get("reason")
    if isinstance(reason, str):
        run.reason = reason
    else:
        _add_problem(run.problems, "missing runner observation field: reason")
    artifacts = envelope.get("artifacts")
    run.artifacts = dict(artifacts) if isinstance(artifacts, Mapping) else {}
    if not isinstance(artifacts, Mapping):
        _add_problem(run.problems, "missing runner observation field: artifacts")
    # 身分預設未核實；envelope 的 SHA 格式本身不是原始來源證據。
    run.identity_verified = False

    source_hashes = _source_file_map(run, envelope)
    _load_instance_roots(run)
    release_path = run.path / "source/release-manifest.json"
    release = _json_object(release_path, run, "source/release-manifest.json")
    release_digest = ""
    if release is not None:
        try:
            release_digest = sha256_file(release_path)
        except OSError:
            release_digest = ""
            _add_problem(run.problems, "unreadable source file: source/release-manifest.json")
        if release.get("schema_version") != 1:
            _add_problem(run.problems, "invalid release manifest schema_version")
        if source_hashes.get("source/release-manifest.json") != release_digest:
            _add_problem(run.problems, "source hash mismatch: source/release-manifest.json")
    release_source_verified = (
        release is not None
        and release.get("schema_version") == 1
        and source_hashes.get("source/release-manifest.json") == release_digest
        and "source/release-manifest.json" in run.verified_sources
    )
    if release_source_verified:
        fields_valid = _check_identity_fields(run)
        identity_matches = _release_identity(run, release, release_digest)
        run.identity_verified = fields_valid and identity_matches
        run.release_manifest = dict(release)
    else:
        _add_problem(run.problems, "artifact identity source unverified: source/release-manifest.json")

    _load_runner_invariants(run, envelope)
    _parse_runner_calls(run, envelope, verdict_only=verdict_only)
    _load_runner_case_results(run, envelope)
    _runner_completion(run, envelope)

    if run.l1_document is not None:
        l1_runner = run.l1_document.get("runner")
        expected_runner = "cargo" if run.runner == "rust-l1" else "pytest"
        if l1_runner != expected_runner:
            _add_problem(run.problems, "runner source identity mismatch: source/l1-results.json")
        if run.runner == "windows-native" and run.l1_document.get("platform") != "windows":
            _add_problem(run.problems, "runner platform mismatch: source/l1-results.json")
    if run.runner == "windows-native":
        context = _json_object(
            run.path / "source/windows-transport-context.json",
            run,
            "source/windows-transport-context.json",
        )
        if context is not None:
            if context.get("schema_version") != "stage3-windows-transport.v1":
                _add_problem(run.problems, "invalid Windows transport context schema_version")
            for field_name in ("platform", "transport", "serial_backend", "port_id"):
                if not _nonempty_string(context.get(field_name)):
                    _add_problem(run.problems, f"missing Windows transport context field: {field_name}")
            if context.get("platform") != "windows":
                _add_problem(run.problems, "Windows transport context platform mismatch")
            if not isinstance(context.get("opened"), bool):
                _add_problem(run.problems, "missing Windows transport context field: opened")
            context_sha = context.get("candidate_context_sha256")
            if not isinstance(context_sha, str) or re.fullmatch(r"[0-9a-f]{64}", context_sha) is None:
                _add_problem(run.problems, "missing Windows transport context field: candidate_context_sha256")


def _not_applicable_document(path: Path) -> dict[str, Any] | None:
    """NA-1：``runner-observation.json`` 的 verdict 為 ``NOT_APPLICABLE`` 時回傳該文件，否則 ``None``。

    讀不到或不是 JSON 物件時回傳 ``None``，交給一般載入路徑記既有的問題。
    """
    try:
        document = json.loads(_read_bytes(path / _RUNNER_OBSERVATION).decode("utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError, RecursionError):
        return None
    if isinstance(document, dict) and document.get("verdict") == _NOT_APPLICABLE_VERDICT:
        return document
    return None


def _has_daemon_identity_rows(path: Path) -> bool:
    """run 目錄內的 daemon 身分檔（ID-4）是否有任何一列。

    只看有沒有內容，不解析：壞掉的列一樣證明 daemon 啟動過。檔案存在卻讀不到時視為有列（fail closed）。
    """
    identity = path / Path(*PurePosixPath(_DAEMON_IDENTITY_RELATIVE).parts)
    if not identity.is_symlink() and not identity.exists():
        return False
    try:
        return bool(_read_bytes(identity).strip())
    except OSError:
        return True


def _load_run(case_id: str, path: Path, report_root: Path, *, verdict_only: bool = False) -> _Run:
    runner = _runner_for_path(path)
    run = _Run(case_id=case_id, runner=runner, path=path, report_root=report_root)
    try:
        na_document = _not_applicable_document(path)
        if na_document is not None:
            # DP-6：NA 紀錄不分 runner（含 bridge），不走一般載入；形狀與處置由 diff_l15 判定。
            run.na_record = na_document
            run.na_entries = tuple(sorted(entry.name for entry in path.iterdir()))
            run.na_daemon_identity = _has_daemon_identity_rows(path)
            return run
        if runner == "bridge":
            _load_bridge_run(run, verdict_only=verdict_only)
        else:
            _load_runner_run(run, verdict_only=verdict_only)
        _check_tail_raw_records(run)
    except Exception as exc:
        _add_problem(run.problems, f"invalid report data: {type(exc).__name__}")
    return run


def _record_integrity_failures(record: Any) -> list[str]:
    """R-M8 (a)：嚴格 base64 解碼、``len`` 等於解碼後位元組數、``crc32`` 為 8 位小寫十六進位且等於其 CRC32。

    base64 不通過時 ``len``／``crc32`` 無從核對，只回報 base64。依據：``sw_core/wal.py`` 與
    ``crates/sw-core/src/wal.rs`` 的寫入規則。
    """
    payload = record.get("payload_b64") if isinstance(record, Mapping) else None
    if not isinstance(payload, str):
        return ["base64"]
    try:
        data = base64.b64decode(payload, validate=True)
    except (binascii.Error, ValueError):
        return ["base64"]
    failures: list[str] = []
    length = record.get("len")
    if type(length) is not int or length != len(data):
        failures.append("len")
    crc = record.get("crc32")
    if not (
        isinstance(crc, str)
        and _CRC32_RE.fullmatch(crc) is not None
        and int(crc, 16) == zlib.crc32(data) & 0xFFFFFFFF
    ):
        failures.append("crc32")
    return failures


def _is_tail_raw(tokens: Sequence[str]) -> bool:
    return tuple(tokens[:len(_TAIL_RAW_COMMAND)]) == _TAIL_RAW_COMMAND


def _check_tail_raw_records(run: _Run) -> None:
    """R-M8 (a) 與 U-27：``log tail-raw`` 回應的每一筆記錄，在任何映射與具名轉換之前先驗。

    - (a) 不通過：該側記 ``wal record integrity: <case> call[i].records[j] <base64|len|crc32>``（判 INFRA），
      該筆標為不可信（不做任何轉換，差異不得核實）。
    - U-27：``mono_ts_ns`` 必須是 ≥ 0 的整數且不是 bool；違反者先記下索引，由 diff_l15 依側別判定
      （B 側 FAIL、A 側 INFRA）。只檢查 ``mono_ts_ns``，``wall_ts``、``cmd_id`` 不在本規則內。
    """
    for index, call in enumerate(run.calls):
        if not call.response_valid or not isinstance(call.response, Mapping):
            continue
        if not _is_tail_raw(_logical_tokens(call.argv)):
            continue
        records = call.response.get("records")
        if not isinstance(records, list):
            continue
        for record_index, record in enumerate(records):
            failures = _record_integrity_failures(record)
            for failure in failures:
                _add_problem(
                    run.problems,
                    f"wal record integrity: {run.case_id} call[{index}].records[{record_index}] {failure}",
                )
            if failures:
                call.tainted_records.add(record_index)
            if not isinstance(record, Mapping):
                continue
            mono = record.get("mono_ts_ns")
            if type(mono) is not int or mono < 0:
                call.mono_format_bad.append(record_index)


def _str_list(value: Any, name: str) -> list[str]:
    if value is None:
        return []
    if not isinstance(value, list) or not all(isinstance(item, str) for item in value):
        raise ValueError(f"正規化規則 {name} 必須為字串清單")
    return list(value)


def _g2_entries(rules: Mapping[str, Any]) -> list[tuple[tuple[str, ...], str]]:
    entries: list[tuple[tuple[str, ...], str]] = []
    value = rules.get("g2_set_paths", [])
    if not isinstance(value, list):
        raise ValueError("g2_set_paths 必須為清單")
    for item in value:
        if not isinstance(item, Mapping):
            raise ValueError("g2_set_paths 項目必須為對映")
        command = item.get("command")
        json_path = item.get("json_path")
        if not isinstance(command, list) or not command or not all(isinstance(token, str) and token for token in command):
            raise ValueError("g2_set_paths.command 必須為非空字串清單")
        if not isinstance(json_path, str) or not json_path or any(not part for part in json_path.split(".")):
            raise ValueError("g2_set_paths.json_path 必須為非空點路徑")
        entries.append((tuple(command), json_path))
    return entries


def _validate_rules(rules: Mapping[str, Any]) -> None:
    unknown = sorted(str(key) for key in rules if key not in _ALLOWED_RULE_KEYS)
    if unknown:
        raise ValueError(f"正規化規則含未知鍵：{unknown}")
    if "g1_exception_message" in rules and not isinstance(rules["g1_exception_message"], bool):
        raise ValueError("g1_exception_message 必須為布林值")
    _str_list(rules.get("volatile_keys"), "volatile_keys")
    _g2_entries(rules)
    if "instance_root_placeholder" in rules and not isinstance(rules["instance_root_placeholder"], str):
        raise ValueError("instance_root_placeholder 必須為字串")
    _validate_b11_rule(rules.get(_B11_RULE_KEY))
    _mapping_rules(rules)
    _argv_option_rules(rules)
    _transform_rules(rules)
    _identity_rules(rules)
    _validate_expected_differences(rules.get("expected_differences", []))


def _validate_expected_differences(entries: Any) -> None:
    """與 ab_expected_differences.schema.json 一致，執行期不增加 schema 依賴。"""
    if not isinstance(entries, list):
        raise ValueError("expected_differences 必須為清單")
    seen: set[tuple[str, tuple[str, ...], str]] = set()
    keys = {"kind", "change_id", "commands", "fields", "cases", "reason"}
    for entry in entries:
        if not isinstance(entry, Mapping) or set(entry) != keys:
            raise ValueError("expected_differences 含未知鍵或缺必要鍵")
        kind = entry["kind"]
        if not isinstance(kind, str) or kind not in _EXPECTED_DIFF_SPECS:
            raise ValueError("expected_differences.kind 未知")
        change, commands, fields, allowed_cases = _EXPECTED_DIFF_SPECS[kind]
        if kind == "bc43_activity_null_to_value":
            if entry["commands"] not in [[list(command)] for command in commands]:
                raise ValueError("活動規則每列必須恰好綁一個已觀測命令")
            commands = (tuple(entry["commands"][0]),)
            allowed_cases = _BC43_ACTIVITY_COMMAND_CASES[commands[0]]
        cases = entry["cases"]
        if (entry["change_id"] != change or entry["commands"] != [list(c) for c in commands]
                or entry["fields"] != list(fields)
                or not isinstance(cases, list) or not cases
                or any(not isinstance(c, str) or c not in allowed_cases for c in cases)
                or len(cases) != len(set(cases))
                or not isinstance(entry["reason"], str) or not entry["reason"].strip()):
            raise ValueError("expected_differences 的來源、命令、欄位或案例超出封閉範圍")
        for command in commands:
            for case in cases:
                key = (kind, command, case)
                if key in seen:
                    raise ValueError("expected_differences 的命令與案例範圍重複")
                seen.add(key)


@dataclass(frozen=True)
class _MappingRule:
    """R-M1／R-M2：一條具名映射。``suffix`` 為真時 ``field`` 是 ``*<後綴>``。"""

    field: str
    suffix: bool
    apply_to: str
    placeholder: str
    consistent: bool

    def matches(self, key: str) -> bool:
        return key.endswith(self.field[1:]) if self.suffix else key == self.field


@dataclass(frozen=True)
class _ArgvOptionRule:
    """R-M4：只作用於 ``option`` 的下一個 token 或 ``=`` 後的值。"""

    option: str
    placeholder: str
    consistent: bool


@dataclass(frozen=True)
class _TransformRule:
    """R-M5：具名轉換綁定的欄位與可選的命令前綴（``None``＝不限命令）。"""

    name: str
    field: str
    commands: tuple[tuple[str, ...], ...] | None

    def applies_to(self, command: Sequence[str]) -> bool:
        if self.commands is None:
            return True
        return any(tuple(command[:len(prefix)]) == prefix for prefix in self.commands)


@dataclass(frozen=True)
class _IdentityRule:
    """R-M6：值等於該側已核實 release manifest 的 ``source`` 宣告值時換成 ``<FIELD>``。"""

    field: str
    source: tuple[str, ...]

    @property
    def placeholder(self) -> str:
        return f"<{self.field.upper()}>"


def _rule_items(rules: Mapping[str, Any], name: str) -> list[Mapping[str, Any]]:
    value = rules.get(name)
    if value is None:
        return []
    if not isinstance(value, list) or not all(isinstance(item, Mapping) for item in value):
        raise ValueError(f"{name} 必須為對映清單")
    return list(value)


def _check_rule_keys(item: Mapping[str, Any], name: str, required: frozenset[str], optional: frozenset[str]) -> None:
    keys = set(item)
    if not required <= keys or not keys <= required | optional:
        raise ValueError(f"{name} 項目的欄位集合不符")


def _check_placeholder(value: Any, consistent: Any, name: str) -> None:
    if not isinstance(value, str) or not value:
        raise ValueError(f"{name}.placeholder 必須為非空字串")
    if not isinstance(consistent, bool):
        raise ValueError(f"{name}.consistent 必須為布林值")
    if consistent and (not value.endswith(_CONSISTENT_SUFFIX) or len(value) <= len(_CONSISTENT_SUFFIX) + 1):
        raise ValueError(f"{name}.placeholder 在 consistent 時必須以 {_CONSISTENT_SUFFIX} 結尾")


def _mapping_rules(rules: Mapping[str, Any]) -> tuple[_MappingRule, ...]:
    """驗證並解析 mappings（R-M1、R-M2、F-14）。"""
    parsed: list[_MappingRule] = []
    for item in _rule_items(rules, "mappings"):
        _check_rule_keys(item, "mappings", _MAPPING_REQUIRED_KEYS, _MAPPING_OPTIONAL_KEYS)
        field_name = item.get("field")
        kind = item.get("kind")
        apply_to = item.get("apply_to")
        consistent = item.get("consistent", False)
        if kind not in _MAPPING_KINDS:
            raise ValueError("mappings.kind 不在允許清單")
        if apply_to not in _MAPPING_APPLY_TO:
            raise ValueError("mappings.apply_to 不在允許清單")
        if not isinstance(item.get("reason"), str) or not item["reason"]:
            raise ValueError("mappings.reason 必須為非空字串")
        _check_placeholder(item.get("placeholder"), consistent, "mappings")
        suffix = kind == "key_suffix"
        if not isinstance(field_name, str) or not field_name:
            raise ValueError("mappings.field 必須為非空字串")
        if suffix and (not field_name.startswith("*") or len(field_name) < 2 or "*" in field_name[1:]):
            raise ValueError("mappings.field 在 key_suffix 時必須為 *<後綴>")
        if not suffix and "*" in field_name:
            raise ValueError("mappings.field 在 key 時不得含 *")
        rule = _MappingRule(field_name, suffix, apply_to, item["placeholder"], consistent)
        # F-14：WAL 記錄欄位上只允許既有已核准的三條映射（內容逐項相同）。
        wal_hits = {key for key in _WAL_RECORD_FIELDS if rule.matches(key)}
        if wal_hits:
            approved = _APPROVED_WAL_MAPPINGS.get(field_name)
            if suffix or approved is None or approved != (kind, apply_to, rule.placeholder, consistent):
                raise ValueError("mappings 不得新增或改寫 WAL 記錄欄位上的映射（F-14）")
        parsed.append(rule)
    return tuple(parsed)


def _argv_option_rules(rules: Mapping[str, Any]) -> tuple[_ArgvOptionRule, ...]:
    """驗證並解析 argv_value_options（R-M4）。"""
    parsed: list[_ArgvOptionRule] = []
    seen: set[str] = set()
    for item in _rule_items(rules, "argv_value_options"):
        _check_rule_keys(item, "argv_value_options", frozenset({"option", "placeholder"}), frozenset({"consistent"}))
        option = item.get("option")
        consistent = item.get("consistent", False)
        if (
            not isinstance(option, str)
            or re.fullmatch(r"--[A-Za-z0-9][A-Za-z0-9-]*", option) is None
            or option in seen
        ):
            raise ValueError("argv_value_options.option 必須為不重複的長選項名稱")
        _check_placeholder(item.get("placeholder"), consistent, "argv_value_options")
        seen.add(option)
        parsed.append(_ArgvOptionRule(option, item["placeholder"], consistent))
    return tuple(parsed)


def _transform_rules(rules: Mapping[str, Any]) -> tuple[_TransformRule, ...]:
    """驗證並解析 value_transforms（R-M5、F-14）。"""
    parsed: list[_TransformRule] = []
    for item in _rule_items(rules, "value_transforms"):
        _check_rule_keys(item, "value_transforms", frozenset({"name", "field"}), frozenset({"commands"}))
        name = item.get("name")
        field_name = item.get("field")
        if name not in _VALUE_TRANSFORMS:
            raise ValueError("value_transforms.name 不在具名轉換清單")
        if not isinstance(field_name, str) or not field_name or "*" in field_name:
            raise ValueError("value_transforms.field 必須為具名欄位")
        bound = _TRANSFORM_BOUND_FIELD.get(name)
        # F-14：wal_ready_nonce 只綁 payload_b64、human_source_client 只綁 source；其他轉換不得綁 WAL 記錄欄位。
        if (bound is not None and field_name != bound) or (bound is None and field_name in _WAL_RECORD_FIELDS):
            raise ValueError("value_transforms 綁定的欄位不符 F-14")
        commands: tuple[tuple[str, ...], ...] | None = None
        if "commands" in item:
            raw_commands = item["commands"]
            if (
                not isinstance(raw_commands, list)
                or not raw_commands
                or not all(
                    isinstance(command, list) and command and all(isinstance(token, str) and token for token in command)
                    for command in raw_commands
                )
            ):
                raise ValueError("value_transforms.commands 必須為非空字串清單的清單")
            commands = tuple(tuple(command) for command in raw_commands)
        parsed.append(_TransformRule(name, field_name, commands))
    return tuple(parsed)


def _identity_rules(rules: Mapping[str, Any]) -> tuple[_IdentityRule, ...]:
    """驗證並解析 identity_values（R-M6；F-14：不得綁 WAL 記錄欄位）。"""
    parsed: list[_IdentityRule] = []
    seen: set[str] = set()
    for item in _rule_items(rules, "identity_values"):
        _check_rule_keys(item, "identity_values", frozenset({"field", "source"}), frozenset())
        field_name = item.get("field")
        source = item.get("source")
        if (
            not isinstance(field_name, str)
            or re.fullmatch(r"[a-z][a-z0-9_]*", field_name) is None
            or field_name in _WAL_RECORD_FIELDS
            or field_name in seen
        ):
            raise ValueError("identity_values.field 必須為不重複、非 WAL 記錄欄位的具名欄位")
        if not isinstance(source, str) or _IDENTITY_SOURCE_RE.fullmatch(source) is None:
            raise ValueError("identity_values.source 必須為點路徑")
        seen.add(field_name)
        parsed.append(_IdentityRule(field_name, tuple(source.split("."))))
    return tuple(parsed)


def _validate_b11_rule(rule: Any) -> None:
    """確認已追認 B11 規則的欄位、型別與語意均完整。"""
    if not isinstance(rule, Mapping):
        raise ValueError(f"{_B11_RULE_KEY} 必須為對映")
    if set(rule) != set(_B11_EXPECTED_RULE):
        raise ValueError(f"{_B11_RULE_KEY} 欄位集合不符")
    commands = rule.get("commands")
    if (
        not isinstance(commands, list)
        or not all(
            isinstance(command, list)
            and command
            and all(type(token) is str and token for token in command)
            for command in commands
        )
        or commands != _B11_EXPECTED_RULE["commands"]
    ):
        raise ValueError(f"{_B11_RULE_KEY}.commands 不符已追認命令清單")
    if type(rule.get("require_rc")) is not int or rule["require_rc"] != _B11_EXPECTED_RULE["require_rc"]:
        raise ValueError(f"{_B11_RULE_KEY}.require_rc 不符已追認值")
    if rule.get("require_ok") is not _B11_EXPECTED_RULE["require_ok"]:
        raise ValueError(f"{_B11_RULE_KEY}.require_ok 不符已追認值")
    for field_name in ("key", "device_prefix", "value"):
        value = rule.get(field_name)
        expected = _B11_EXPECTED_RULE[field_name]
        if type(value) is not str or value != expected:
            raise ValueError(f"{_B11_RULE_KEY}.{field_name} 不符已追認值")


def _load_rules_bytes(rules_path: Path) -> tuple[dict[str, Any], bytes]:
    """以 bytes 讀取並驗證 A/B 正規化契約，同時回傳實際讀到的位元組（§4.1 第 4 點的 ``rules_sha256``）。"""
    try:
        raw = _read_bytes(Path(rules_path))
        document = yaml.safe_load(raw.decode("utf-8"))
        if not isinstance(document, Mapping):
            raise ValueError("正規化規則必須為對映")
        _validate_rules(document)
    except (OSError, UnicodeError, ValueError, yaml.YAMLError) as exc:
        raise _harness(f"A/B 正規化規則無法載入：{exc}") from exc
    return dict(document), raw


def load_rules(rules_path: Path) -> dict[str, Any]:
    """以 bytes 讀取並驗證 A/B 正規化契約。"""
    return _load_rules_bytes(rules_path)[0]


def _canonical(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=True)


def _sort_json_path(value: Any, parts: Sequence[str]) -> Any:
    if not parts:
        if isinstance(value, list):
            return sorted(value, key=_canonical)
        return value
    if isinstance(value, Mapping):
        result = {key: _copy_json(child) for key, child in value.items()}
        first = parts[0]
        if first in result:
            result[first] = _sort_json_path(result[first], parts[1:])
        return result
    return value


def _copy_json(value: Any) -> Any:
    if isinstance(value, Mapping):
        return {key: _copy_json(child) for key, child in value.items()}
    if isinstance(value, list):
        return [_copy_json(child) for child in value]
    return value


def _root_substitute(value: str, root: str, placeholder: str) -> str:
    if not root:
        return value
    variants = {root, root.replace("/", "\\"), root.replace("\\", "/")}
    for variant in sorted(variants, key=lambda item: (-len(item), item)):
        pattern = re.compile(
            rf"(?<![{_ROOT_SEGMENT_CHARS}]){re.escape(variant)}(?=[/\\]|\Z)"
        )
        value = pattern.sub(lambda _match: placeholder, value)
    return value


def _root_key(path: str) -> str:
    """判斷「同一路徑」用的鍵：分隔符統一為 ``/``，Windows 磁碟機字母不分大小寫（與替換一致，N1a-12 第 4 點補充）。"""
    key = path.replace("\\", "/")
    if _WINDOWS_ROOT_RE.match(key):
        key = key[0].upper() + key[1:]
    return key


class _RootPlan:
    """一側的實例根替換計畫：推導根（占位符 ``<ROOT>``）、可信宣告根（``<ROOT:label>``）與不可信字面值。

    - 沒有宣告根也沒有不可信字面值時，值與鍵都走原本逐根依序替換的程式碼路徑，行為與 N1a 之前完全相同（N1a-9）。
    - 否則值以「單次掃描、由長到短」替換（N1a-7、N1a-12 第 4 點）：占位符不會製造新的路徑段邊界，
      每個位置取成立的最長字面值，根的前一字元與後一字元都在原字串上判斷，選定的區段不再重複計算。
    - 不可信字面值（N1a-12 第 3 點）只參與掃描：命中時保留原字串、不替換，用來讓較長的不可信根蓋過較短的可信根；
      ``mask`` 命中時改寫成 ``<U>`` 並截斷。
    - 推導根與宣告根（可信或不可信）是同一路徑時以宣告根為準（N1a-8）。
    - 物件的鍵只替換推導根（N1a-6）；宣告根不替換鍵。
    - Windows 磁碟機字母不分大小寫（N1a-12 第 4 點補充）；路徑其餘部分照字面比對。
    - ``track`` 為真時，``value`` 回傳帶原始字串的 ``_Leaf``（N1a-12 第 5 點）。
    """

    def __init__(
        self,
        derived: Sequence[str],
        declared: Sequence[tuple[str, str]],
        placeholder: str,
        untrusted: Sequence[str] = (),
        *,
        track: bool = False,
    ) -> None:
        declared_keys = {_root_key(path) for _label, path in declared} | {_root_key(path) for path in untrusted}
        self._placeholder = placeholder
        self._track = track
        self._derived = tuple(root for root in derived if root)
        self._key_roots = tuple(root for root in self._derived if _root_key(root) not in declared_keys)
        self._pattern: re.Pattern[str] | None = None
        # 值為 None 表示不可信字面值：命中時保留原字串（value）或截斷（mask）。
        self._table: dict[str, str | None] = {}
        if declared or untrusted:
            for root in self._key_roots:
                self._add_variants(root, placeholder)
            for label, path in declared:
                self._add_variants(path, f"<ROOT:{label}>", fold_drive=True)
            for path in untrusted:
                self._add_variants(path, None, fold_drive=True)
            alternatives = sorted(self._table, key=lambda item: (-len(item), item))
            self._pattern = re.compile(
                rf"(?<![{_ROOT_SEGMENT_CHARS}])(?:{'|'.join(re.escape(item) for item in alternatives)})(?=[/\\]|\Z)"
            )

    def _add_variants(self, root: str, replacement: str | None, *, fold_drive: bool = False) -> None:
        variants = {root, root.replace("/", "\\"), root.replace("\\", "/")}
        if fold_drive and _WINDOWS_ROOT_RE.match(root):
            variants |= {item[0].upper() + item[1:] for item in variants}
            variants |= {item[0].lower() + item[1:] for item in variants}
        for variant in sorted(variants):
            self._table.setdefault(variant, replacement)

    def _substitute(self, text: str) -> str:
        if self._pattern is None:
            for root in self._derived:
                text = _root_substitute(text, root, self._placeholder)
            return text

        def replace(match: re.Match[str]) -> str:
            replacement = self._table[match.group(0)]
            return match.group(0) if replacement is None else replacement

        return self._pattern.sub(replace, text)

    def value(self, text: str) -> str:
        result = self._substitute(text)
        return _Leaf(result, text) if self._track else result

    def mask(self, text: str) -> tuple[str, bool]:
        """N1a-12 第 5 點的遮罩（已知側）：可信根與推導根改寫成占位符，命中不可信字面值就截斷。

        回傳 ``(截斷前的文字, 是否截斷)``；截斷時文字不含 ``<U>`` 標記本身，之後的字元全部捨棄。
        """
        if self._pattern is None:
            return self._substitute(text), False
        parts: list[str] = []
        position = 0
        for match in self._pattern.finditer(text):
            parts.append(text[position:match.start()])
            replacement = self._table[match.group(0)]
            if replacement is None:
                return "".join(parts), True
            parts.append(replacement)
            position = match.end()
        parts.append(text[position:])
        return "".join(parts), False

    def key(self, text: str) -> str:
        for root in self._key_roots:
            text = _root_substitute(text, root, self._placeholder)
        return text


_UNMAPPED = object()


class _Verbatim:
    """R-M8 (a) 不通過的記錄：比較時保留原值、不做任何轉換（只登錄 consistent 計數器，讓編號與另一側對齊）。"""

    __slots__ = ("value",)

    def __init__(self, value: Any) -> None:
        self.value = value


class _Numbering:
    """R-M3：consistent 占位符依「首次出現順序」在同一 run 內編號；同一占位符樣板共用一個計數器。"""

    def __init__(self) -> None:
        self._tables: dict[str, dict[str, int]] = {}

    def number(self, template: str, value: Any) -> str:
        table = self._tables.setdefault(template, {})
        key = _canonical(value)
        if key not in table:
            table[key] = len(table) + 1
        return f"{template[:-len(_CONSISTENT_SUFFIX)]}:{table[key]}>"


def _with_raw(text: str, original: str) -> str:
    """保留 N1a-12 的原始葉：``original`` 是 ``_Leaf`` 時，轉換結果也帶同一個原始字串。"""
    return _Leaf(text, original.raw) if isinstance(original, _Leaf) else text


class _SideNormalizer:
    """一側 run 的正規化器（design-newwork §3.3、F-3 第 2 步）。

    依序處理每個呼叫的 argv 與回應，argv 與回應共用同一組 consistent 計數器（R-M3、R-M4）。回應依序套用：
    volatile（刪除前先登錄 consistent 值）、G1、mappings（R-M1／R-M2）、identity_values（R-M6）、具名轉換（R-M5）、
    N1a 根替換。G2 排序依配對結果另行套用（``_apply_g2``）。foreign_holders 子樹照舊原樣保留（B11）。
    ``log tail-raw`` 回應中 R-M8 (a) 不通過的記錄不做任何轉換；``wal_ready_nonce`` 只作用於通過 R-M8 (a) 的記錄。
    """

    def __init__(
        self,
        rules: Mapping[str, Any],
        *,
        argv_plan: _RootPlan,
        value_plan: _RootPlan,
        release_manifest: Mapping[str, Any] | None = None,
        track: bool = False,
    ) -> None:
        self._volatile = frozenset(_str_list(rules.get("volatile_keys"), "volatile_keys"))
        if rules.get("expected_differences"):
            # BC-43：時間字串仍由既有 *_at 映射處理，但 null／缺鍵不得被整鍵刪除遮住。
            self._volatile -= {"last_tx_at", "last_probe_at"}
        self._g1 = bool(rules.get("g1_exception_message", False))
        self._foreign_key = rules[_B11_RULE_KEY]["key"]
        self._mappings = _mapping_rules(rules)
        self._argv_options = _argv_option_rules(rules)
        self._transforms = _transform_rules(rules)
        self._argv_plan = argv_plan
        self._value_plan = value_plan
        self._track = track
        self._numbering = _Numbering()
        # R-M6：只採用該側已核實 release manifest 的非空字串宣告值。
        self._identity: dict[str, tuple[str, str]] = {}
        for rule in _identity_rules(rules):
            declared = _nested(release_manifest, *rule.source) if release_manifest is not None else None
            if isinstance(declared, str) and declared:
                self._identity[rule.field] = (declared, rule.placeholder)

    def _placeholder(self, template: str, consistent: bool, value: Any) -> str:
        return self._numbering.number(template, value) if consistent else template

    # --- argv（R-M4） --------------------------------------------------------

    def argv(self, argv: Sequence[str]) -> tuple[str, ...]:
        tokens = _logical_tokens(argv)
        replaced: dict[int, str] = {}
        index = 0
        while index < len(tokens):
            token = tokens[index]
            if token == "--":
                break
            for rule in self._argv_options:
                if token == rule.option and index + 1 < len(tokens):
                    replaced[index + 1] = self._placeholder(rule.placeholder, rule.consistent, tokens[index + 1])
                    index += 1
                    break
                if token.startswith(f"{rule.option}="):
                    value = token[len(rule.option) + 1:]
                    replaced[index] = f"{rule.option}={self._placeholder(rule.placeholder, rule.consistent, value)}"
                    break
            index += 1
        result: list[str] = []
        for position, token in enumerate(tokens):
            if position in replaced:
                result.append(_Leaf(replaced[position], token) if self._track else replaced[position])
            else:
                result.append(self._argv_plan.value(token))
        return tuple(result)

    # --- 回應 ----------------------------------------------------------------

    def response(self, response: Any, command: Sequence[str], *, tainted: Iterable[int] = ()) -> Any:
        transforms: dict[str, list[_TransformRule]] = {}
        nonce = False
        for rule in self._transforms:
            if not rule.applies_to(command):
                continue
            if rule.name == "wal_ready_nonce":
                nonce = True
            else:
                transforms.setdefault(rule.field, []).append(rule)
        tainted_set = frozenset(tainted)
        if _is_tail_raw(command) and isinstance(response, Mapping) and isinstance(response.get("records"), list):
            records: list[Any] = []
            for record_index, record in enumerate(response["records"]):
                if record_index in tainted_set:
                    records.append(_Verbatim(record))
                elif nonce and isinstance(record, Mapping):
                    records.append(_ready_nonce_record(record))
                else:
                    records.append(record)
            response = {**response, "records": records}
        return self._walk(response, transforms)

    def _walk(self, value: Any, transforms: Mapping[str, list[_TransformRule]]) -> Any:
        if isinstance(value, _Verbatim):
            self._walk(value.value, transforms)  # 只為登錄 consistent 計數器（R-M3），結果不用
            return _copy_json(value.value)
        if isinstance(value, Mapping):
            exception_message = self._g1 and value.get("error_code") == _EXCEPTION
            grouped: dict[Any, list[Any]] = {}
            for key, child in value.items():
                if isinstance(key, str) and key in self._volatile:
                    # R-M3：volatile 鍵整鍵刪除，但 consistent 映射的值要在刪除前先登錄。
                    self._mapped(key, child)
                    continue
                if exception_message and key == "message":
                    continue
                if key == self._foreign_key:
                    grouped.setdefault(key, []).append(_copy_json(child))
                    continue
                new_key = self._value_plan.key(key) if isinstance(key, str) else key
                grouped.setdefault(new_key, []).append(self._child(key, child, transforms))
            return {
                key: values[0] if len(values) == 1 else sorted(values, key=_canonical)
                for key, values in grouped.items()
            }
        if isinstance(value, list):
            return [self._walk(child, transforms) for child in value]
        if isinstance(value, str):
            return self._value_plan.value(value)
        return value

    def _child(self, key: Any, child: Any, transforms: Mapping[str, list[_TransformRule]]) -> Any:
        if isinstance(key, str):
            mapped = self._mapped(key, child)
            if mapped is not _UNMAPPED:
                return mapped
            identity = self._identity.get(key)
            if identity is not None and isinstance(child, str) and child == identity[0]:
                return identity[1]
            rules = transforms.get(key)
            if rules and isinstance(child, str):
                text = self._value_plan.value(child)
                for rule in rules:
                    text = self._transform(rule.name, child, text)
                return text
        return self._walk(child, transforms)

    def _transform(self, name: str, original: str, text: str) -> str:
        if name == "embedded_decimal":
            return _with_raw(_EMBEDDED_DECIMAL_RE.sub("<NUM>", text), text)
        if name == "log_filename_timestamp":
            return _with_raw(_LOG_FILENAME_TS_RE.sub("_<LOG_TS>.log", text), text)
        if name == "human_source_client":
            # F-14：只在原值完全符合 ^human:[0-9a-f]{12}$ 時轉換；其他值照常比較。
            match = _HUMAN_SOURCE_CLIENT_RE.fullmatch(original)
            if match is None:
                return text
            return _with_raw(f"human:{self._numbering.number(_HUMAN_CLIENT_TEMPLATE, match.group(1))}", text)
        return text

    def _mapped(self, key: str, value: Any) -> Any:
        """R-M1／R-M2：第一條欄位相符且 apply_to 接受該值的映射；沒有時回傳 ``_UNMAPPED``（保留原值照常比較）。"""
        for rule in self._mappings:
            if not rule.matches(key):
                continue
            result = self._apply_mapping(rule, value)
            if result is not _UNMAPPED:
                return result
        return _UNMAPPED

    def _apply_mapping(self, rule: _MappingRule, value: Any) -> Any:
        apply_to = rule.apply_to
        if apply_to == "non_null_string":
            accepted = isinstance(value, str)
        elif apply_to == "non_null_int":
            accepted = type(value) is int
        elif apply_to == "non_null_number":
            accepted = type(value) in (int, float)
        elif apply_to == "loopback_endpoint":
            match = _LOOPBACK_ENDPOINT_RE.fullmatch(value) if isinstance(value, str) else None
            accepted = match is not None and int(match.group(1)) <= 65535
        elif apply_to == "int_list_elements":
            if not isinstance(value, list) or not all(type(item) is int for item in value):
                return _UNMAPPED
            return [self._placeholder(rule.placeholder, rule.consistent, item) for item in value]
        else:  # pragma: no cover - _mapping_rules 已限定 apply_to
            accepted = False
        if not accepted:
            return _UNMAPPED
        return self._placeholder(rule.placeholder, rule.consistent, value)


def _ready_nonce_record(record: Mapping[str, Any]) -> Mapping[str, Any]:
    """R-M5 wal_ready_nonce：記錄已通過 R-M8 (a)；解碼內容的 ``__READY__<hex>`` 換成 ``__READY__<NONCE>``，
    並把 ``crc32``、``len`` 換成占位符。內容沒有 nonce 時不轉換。"""
    data = base64.b64decode(record["payload_b64"], validate=True)
    replaced, count = _READY_NONCE_RE.subn(b"__READY__<NONCE>", data)
    if not count:
        return record
    return {
        **record,
        "payload_b64": base64.b64encode(replaced).decode("ascii"),
        "crc32": "<CRC32>",
        "len": "<LEN>",
    }


def _apply_g2(normalized: Any, rules: Mapping[str, Any]) -> Any:
    for _, json_path in _g2_entries(rules):
        normalized = _sort_json_path(normalized, json_path.split("."))
    return normalized


def normalize_response(
    obj: Any,
    *,
    rules: Mapping[str, Any],
    instance_root: str,
    roots: Sequence[tuple[str, str]] = (),
) -> Any:
    """套用 G1、G2、volatile 欄位、具名映射（R-M1／R-M2）、不限命令的具名轉換與實例根目錄替換規則。

    ``instance_root`` 是推導出的單一實例根（占位符 ``<ROOT>``）；``roots`` 是產生端宣告的
    ``(label, path)``（N1a，占位符 ``<ROOT:label>``，只替換字串值、不替換物件的鍵）。
    單一回應沒有命令與 release manifest，所以限定命令的具名轉換與 identity_values 不適用；consistent 編號只在這次呼叫內。
    """
    if not isinstance(rules, Mapping):
        raise _harness("normalize_response 的 rules 必須為對映")
    if not isinstance(instance_root, str):
        raise _harness("normalize_response 的 instance_root 必須為字串")
    if isinstance(roots, (str, bytes)) or not all(
        isinstance(item, (tuple, list)) and len(item) == 2
        and all(isinstance(part, str) and part for part in item)
        for item in roots
    ):
        raise _harness("normalize_response 的 roots 必須為 (label, path) 字串序列")
    try:
        _validate_rules(rules)
    except ValueError as exc:
        raise _harness(f"A/B 正規化規則無效：{exc}") from exc
    placeholder = rules.get("instance_root_placeholder", "<ROOT>")
    plan = _RootPlan((instance_root,) if instance_root else (), [(item[0], item[1]) for item in roots], placeholder)
    normalizer = _SideNormalizer(rules, argv_plan=plan, value_plan=plan)
    return _apply_g2(normalizer.response(obj, ()), rules)


def _logical_argv(
    argv: Sequence[str], *, roots: Sequence[str] = (), placeholder: str = "<ROOT>",
    declared: Sequence[tuple[str, str]] = (),
) -> tuple[str, ...]:
    """依 root parser 邊界移除 CLI 路徑及實例路由選項，保留其餘 token，並替換實例根。"""
    plan = _RootPlan(roots, declared, placeholder)
    return tuple(plan.value(token) for token in _logical_tokens(argv))


def _logical_tokens(argv: Sequence[str]) -> list[str]:
    """依 root parser 邊界移除 CLI 路徑及實例路由選項，回傳尚未替換的 token（N1a-12 的「原始葉」）。"""
    tokens = _argv_without_cli_path(argv)
    output: list[str] = []
    index = 0
    while index < len(tokens):
        token = tokens[index]
        if token == "--":
            output.extend(tokens[index:])
            break
        if token in _INSTANCE_ENDPOINT_FLAGS:
            index += 2 if index + 1 < len(tokens) else 1
            continue
        option, separator, _ = token.partition("=")
        if separator and option in _INSTANCE_ENDPOINT_FLAGS:
            index += 1
            continue
        if token in _ROOT_VALUE_OPTIONS:
            output.append(token)
            if index + 1 < len(tokens):
                output.append(tokens[index + 1])
                index += 2
            else:
                index += 1
            continue
        if separator and option in _ROOT_VALUE_OPTIONS:
            output.append(token)
            index += 1
            continue
        if token in _ROOT_SWITCH_OPTIONS or (token.startswith("-") and len(token) > 2 and set(token[1:]) == {"v"}):
            output.append(token)
            index += 1
            continue
        if token.startswith("-"):
            # 未知選項可能是子命令語法或 root parser 縮寫；保守保留後續全部輸入。
            output.extend(tokens[index:])
            break
        # root parser 在第一個位置參數處進入子命令；後續 token 都由子命令解析。
        output.extend(tokens[index:])
        break
    return output


def _argv_without_cli_path(argv: Sequence[str]) -> list[str]:
    """移除 argv[0] 的 serialwrap 執行檔或帶路徑的執行檔。"""
    tokens = list(argv)
    if tokens:
        first = tokens[0]
        basename = Path(first.replace("\\", "/")).name.lower()
        if (basename in {"serialwrap", "serialwrap.exe", "serialwrap.py"}
                or "/" in first or "\\" in first):
            tokens = tokens[1:]
    return tokens


def _has_logical_command(argv: Sequence[str]) -> bool:
    """判斷移除 CLI 路徑與全域選項值後是否仍有 root 子命令位置參數。"""
    tokens = _argv_without_cli_path(argv)
    index = 0
    while index < len(tokens):
        token = tokens[index]
        if token == "--":
            return any(value.strip() for value in tokens[index + 1:])
        if token in _INSTANCE_ENDPOINT_FLAGS:
            index += 2 if index + 1 < len(tokens) else 1
            continue
        option, separator, _ = token.partition("=")
        if separator and option in _INSTANCE_ENDPOINT_FLAGS:
            index += 1
            continue
        if token in _ROOT_VALUE_OPTIONS:
            index += 2 if index + 1 < len(tokens) else 1
            continue
        if separator and option in _ROOT_VALUE_OPTIONS:
            index += 1
            continue
        if token in _ROOT_SWITCH_OPTIONS or (token.startswith("-") and len(token) > 2 and set(token[1:]) == {"v"}):
            index += 1
            continue
        if token.startswith("-"):
            return False
        return bool(token.strip())
    return False


def _rules_for_calls(
    rules: Mapping[str, Any], left_command: Sequence[str], right_command: Sequence[str],
    *, root_related: bool = False,
) -> dict[str, Any]:
    """兩側 argv 相等時才套用 G2。``root_related`` 為真（兩側 argv 只有與根有關的差異，N1a-12 補充二第 4 點）視為相等；
    該 argv 差異本身仍是一筆與根有關的差異（由呼叫端記錄），這裡只決定 G2 是否照常套用。
    """
    if tuple(left_command) != tuple(right_command) and not root_related:
        return {**rules, "g2_set_paths": []}
    selected = [
        item for item in rules.get("g2_set_paths", [])
        if isinstance(item, Mapping)
        and isinstance(item.get("command"), list)
        and tuple(left_command[:len(item["command"])]) == tuple(item["command"])
        and tuple(right_command[:len(item["command"])]) == tuple(item["command"])
    ]
    return {**rules, "g2_set_paths": selected}


def _b11_rule_applies(call: _Call, rules: Mapping[str, Any]) -> bool:
    """依正規化契約檢查已追認 B11 規則的命令與成功狀態。"""
    rule = rules[_B11_RULE_KEY]
    allowed_commands = {tuple(command) for command in rule["commands"]}
    return (
        _logical_argv(call.argv) in allowed_commands
        and isinstance(call.rc, int)
        and not isinstance(call.rc, bool)
        and call.rc == rule["require_rc"]
        and call.response_valid
        and isinstance(call.response, Mapping)
        and call.response.get("ok") is rule["require_ok"]
    )


def _b11_foreign_holders_is_safe(response: Mapping[str, Any], rules: Mapping[str, Any]) -> bool:
    """只允許空快照或 /dev/ 絕對裝置路徑對應該 daemon 自身 PID。"""
    rule = rules[_B11_RULE_KEY]
    holders = response.get(rule["key"])
    if not isinstance(holders, Mapping):
        return False
    if not holders:
        return True
    pid = response.get("pid")
    if not isinstance(pid, int) or isinstance(pid, bool):
        return False
    def self_pid(value: Any) -> bool:
        return isinstance(value, int) and not isinstance(value, bool) and value == pid

    for name, holder in holders.items():
        if not isinstance(name, str) or not name.startswith(rule["device_prefix"]):
            return False
        if self_pid(holder):
            continue
        # Python unknown_holder_devices 的實際輸出；未知 PID 或額外欄位一律保留。
        if (not isinstance(holder, Mapping) or set(holder) != {"device", "holder_unknown", "pids"}
                or holder["device"] != name or holder["holder_unknown"] is not True
                or not isinstance(holder["pids"], list) or not holder["pids"]
                or not all(self_pid(value) for value in holder["pids"])):
            return False
    return True


def _call_response(call: _Call, rules: Mapping[str, Any]) -> Any:
    if not call.response_valid:
        return None
    # B11 必須等兩側一起判斷；不能先刪掉一側安全快照。
    return call.response


def _first_difference(left: Any, right: Any, path: str) -> str | None:
    if isinstance(left, Mapping) and isinstance(right, Mapping):
        for key in sorted(set(left) | set(right), key=str):
            child_path = f"{path}.{key}"
            if key not in left or key not in right:
                return child_path
            difference = _first_difference(left[key], right[key], child_path)
            if difference is not None:
                return difference
        return None
    if isinstance(left, list) and isinstance(right, list):
        for index, (a_item, b_item) in enumerate(zip(left, right)):
            difference = _first_difference(a_item, b_item, f"{path}.{index}")
            if difference is not None:
                return difference
        return None if len(left) == len(right) else path
    return None if _canonical(left) == _canonical(right) else path


# ---------------------------------------------------------------------------
# N1a-12：根證據不可信時，一筆差異何時仍算 verified（編排者裁決 2026-12-17）。
#
# 只用 roots 文件列出的字面值判斷「與根有關」，不用正規式猜路徑形狀（N1a-11）：
# - 可信 label 集合 T、不可信字面值 U 見 ``_pair_side_roots``；
# - 一處差異與根有關＝兩側原始葉字串的遮罩比較（``_mask_related``）；
# - 其餘差異（獨立差異）維持原判；同一呼叫只要有一處獨立差異就回報一筆 verified 差異，全部與根有關才回報一筆未核實差異。
# ---------------------------------------------------------------------------


def _is_absolute_root_path(path: str) -> bool:
    """N1a-12 第 3 點：POSIX 以 ``/`` 開頭；Windows 為 ``X:\\`` 或 ``X:/`` 開頭。相對路徑與非路徑字串不算。"""
    return path.startswith("/") or _WINDOWS_ROOT_RE.match(path) is not None


def _untrusted_literal(path: str) -> str:
    """N1a-12 補充二第 3 點：建立 U 時，字面值先去掉結尾的 ``/`` 與 ``\\``。

    不合法的根（例如帶尾端分隔符）仍以去掉分隔符的形式出現在值裡，不去掉的話右邊界（後一字元須為分隔符或字串結尾）不成立。
    去掉後成為空字串或只剩 ``X:`` 時保留原值（``/``、``C:\\`` 本身不能變成空字串或磁碟機字母）。
    """
    stripped = path.rstrip("/\\")
    if not stripped or _DRIVE_ONLY_RE.fullmatch(stripped):
        return path
    return stripped


def _sole_valid_entries(run: _Run) -> dict[str, _RootEntry]:
    """label 在該側文件恰好出現一次、通過 N1a-3／N1a-4、且 path 沒有與同側其他項目重複的項目（依 label）。"""
    label_counts: dict[str, int] = {}
    path_counts: dict[str, int] = {}
    for entry in run.root_entries:
        if entry.label is not None:
            label_counts[entry.label] = label_counts.get(entry.label, 0) + 1
        if entry.path is not None:
            key = _root_key(entry.path)
            path_counts[key] = path_counts.get(key, 0) + 1
    return {
        entry.label: entry
        for entry in run.root_entries
        if entry.ok and entry.label is not None and entry.path is not None
        and label_counts[entry.label] == 1 and path_counts[_root_key(entry.path)] == 1
    }


def _pair_side_roots(run_a: _Run, run_b: _Run) -> tuple[_SideRoots, _SideRoots]:
    """N1a-12 第 1～3 點：兩側的側狀態、可信 label 集合 T 與各側不可信字面值 U_s。

    非 ``contract-blackbox``／``windows-native`` 的 run pair 不適用：兩側皆視為已知、T 與 U 皆空。
    """
    if run_a.runner not in _ROOTS_RUNNERS or run_b.runner not in _ROOTS_RUNNERS:
        return _SideRoots(True), _SideRoots(True)
    trusted_labels: frozenset[str] = frozenset()
    if run_a.roots_known and run_b.roots_known:
        trusted_labels = frozenset(_sole_valid_entries(run_a)) & frozenset(_sole_valid_entries(run_b))

    def side(run: _Run) -> _SideRoots:
        if not run.roots_known:
            return _SideRoots(False)
        trusted = tuple(
            (entry.label, entry.path) for entry in run.root_entries
            if entry.label in trusted_labels and entry.path is not None
        )
        untrusted = tuple(dict.fromkeys(
            _untrusted_literal(entry.path) for entry in run.root_entries
            if entry.label not in trusted_labels and entry.path and _is_absolute_root_path(entry.path)
        ))
        return _SideRoots(True, trusted, untrusted)

    return side(run_a), side(run_b)


def _roots_untrusted(side_a: _SideRoots, side_b: _SideRoots) -> bool:
    """任一側未知，或任一側有不可信字面值；否則（U 為空）行為與可信路徑完全相同（N1a-12 第 8 點）。"""
    return not (side_a.known and side_b.known) or bool(side_a.untrusted or side_b.untrusted)


def _raw_leaf(leaf: str) -> str:
    return leaf.raw if isinstance(leaf, _Leaf) else str(leaf)


def _unknown_side_cut(raw: str) -> int | None:
    """N1a-12 補充二第 2 點、補充三：未知側的截斷點＝第一個絕對路徑的起點；沒有絕對路徑時回 ``None``。

    ``X:\\``、``X:/`` 之前截在磁碟機字母上（否則截在第一個分隔符會多留下 ``X:``，與已知側命中不可信根的截斷點對不齊）；
    其餘截在第一個 ``/`` 或 ``\\``。補充三：磁碟機字母須符合規則 4 的左邊界（``_DRIVE_PATH_START_RE``），
    不符合的 ``X:``（例如 ``file:/`` 的 ``e:/``）只是一般文字，改截在其後的第一個分隔符。
    磁碟機字母一定在它自己的分隔符之前，所以取兩者較小的位置即可。
    """
    separator = next((index for index, char in enumerate(raw) if char in "/\\"), None)
    drive = _DRIVE_PATH_START_RE.search(raw)
    candidates = [index for index in (separator, drive.start() if drive else None) if index is not None]
    return min(candidates, default=None)


def _side_mask(side: _SideRoots, plan: _RootPlan, leaf: str) -> tuple[str, bool]:
    """N1a-12 第 5 點的遮罩：已知側依 ``plan.mask``；未知側在第一個絕對路徑的起點截斷（補充二第 2 點）。"""
    raw = _raw_leaf(leaf)
    if side.known:
        return plan.mask(raw)
    cut = _unknown_side_cut(raw)
    return (raw, False) if cut is None else (raw[:cut], True)


def _mask_related(mask_a: tuple[str, bool], mask_b: tuple[str, bool]) -> bool:
    """兩側遮罩後的葉字串是否「與根有關」（至少一側被截斷，且符合下列之一）：

    - 兩側都截斷：截斷前的部分完全相同；
    - 只有一側截斷，截斷前的部分為 p：另一側的遮罩字串以 p 開頭，且 p 之後緊接 ``<ROOT``、``/``、``\\``，
      或符合左邊界的 ``X:\\``／``X:/``（補充三，``_DRIVE_PATH_START_RE``）。

    左邊界要看 p 的最後一個字元，所以比對用 ``match(other, len(prefix))``（lookbehind 看得到 ``pos`` 之前的字元），
    不能先把字串切掉 p 再比對：切片後每個位置都變成字串開頭，左邊界就形同虛設。
    """
    (text_a, cut_a), (text_b, cut_b) = mask_a, mask_b
    if cut_a and cut_b:
        return text_a == text_b
    if not (cut_a or cut_b):
        return False
    prefix, other = (text_a, text_b) if cut_a else (text_b, text_a)
    if not other.startswith(prefix):
        return False
    if other.startswith(("<ROOT", "/", "\\"), len(prefix)):
        return True
    return _DRIVE_PATH_START_RE.match(other, len(prefix)) is not None


_LeafRelated = Callable[[str, str], bool]


def _leaf_related(side_a: _SideRoots, plan_a: _RootPlan, side_b: _SideRoots, plan_b: _RootPlan) -> _LeafRelated:
    def related(leaf_a: str, leaf_b: str) -> bool:
        return _mask_related(_side_mask(side_a, plan_a, leaf_a), _side_mask(side_b, plan_b, leaf_b))

    return related


def _argv_root_related(left: Sequence[str], right: Sequence[str], related: _LeafRelated) -> bool:
    """argv 逐 token（每個 token 是一個葉）：token 數相同，且每個不同的 token 都與根有關。"""
    return len(left) == len(right) and all(
        related(a, b) for a, b in zip(left, right) if a != b
    )


def _collect_differences(
    left: Any, right: Any, path: str, found: list[tuple[str, tuple[str, str] | None]],
) -> None:
    """依 ``_first_difference`` 的走法列出全部差異。字串葉對字串葉回傳 ``(左, 右)``；其餘（結構差異、型別不同、
    鍵集合不同、串列長度不同、非字串葉）回傳 ``None``，一律是獨立差異。"""
    if isinstance(left, Mapping) and isinstance(right, Mapping):
        for key in sorted(set(left) | set(right), key=str):
            child_path = f"{path}.{key}"
            if key not in left or key not in right:
                found.append((child_path, None))
                continue
            _collect_differences(left[key], right[key], child_path, found)
        return
    if isinstance(left, list) and isinstance(right, list):
        for index, (a_item, b_item) in enumerate(zip(left, right)):
            _collect_differences(a_item, b_item, f"{path}.{index}", found)
        if len(left) != len(right):
            found.append((path, None))
        return
    if _canonical(left) == _canonical(right):
        return
    found.append((path, (left, right) if isinstance(left, str) and isinstance(right, str) else None))


# (差異路徑, 字串葉對或 None) → 是否不可核實。
_Dependent = Callable[[str, Any], bool]


def _field_difference_row(
    left: Any, right: Any, path: str, dependent: _Dependent,
) -> list[tuple[str, bool]]:
    """一個頂層欄位的差異列 ``(路徑, 是否不可核實)``：有獨立差異就指向第一個獨立差異，否則指向第一個差異。

    ``dependent(路徑, 葉字串對)`` 判斷一處差異是否不可核實：與根有關（N1a-12），或落在 R-M8 (a)／U-27 標為
    不可信的 WAL 記錄欄位內（N1b-1a）。
    """
    found: list[tuple[str, tuple[str, str] | None]] = []
    _collect_differences(left, right, path, found)
    if not found:
        return []
    for difference_path, pair in found:
        if not dependent(difference_path, pair):
            return [(difference_path, False)]
    return [(found[0][0], True)]


def _guarded_value_rows(left: Any, right: Any, path: str, dependent: _Dependent) -> list[tuple[str, bool]]:
    """根證據不可信或有不可信 WAL 記錄時的值差異：每個頂層欄位一列（同可信路徑的粒度），標記該列是否不可核實。"""
    if isinstance(left, Mapping) and isinstance(right, Mapping):
        rows: list[tuple[str, bool]] = []
        for key in sorted(set(left) | set(right), key=str):
            child_path = f"{path}.{key}"
            if key not in left or key not in right:
                rows.append((child_path, False))
                continue
            rows.extend(_field_difference_row(left[key], right[key], child_path, dependent))
        return rows
    return _field_difference_row(left, right, path, dependent)


def _under_any(path: str, prefixes: Iterable[str]) -> bool:
    return any(path == prefix or path.startswith(f"{prefix}.") for prefix in prefixes)


def _untrusted_record_paths(call_a: _Call, call_b: _Call, prefix: str) -> frozenset[str]:
    """同一呼叫中不可核實的 WAL 記錄路徑；``prefix`` 是該呼叫的差異路徑前綴（``call[i]``、``op[<op_id>].…``）。

    - R-M8 (a) 不通過（任一側）：整筆記錄 ``<prefix>.records.j``（位元組不可信，判 INFRA）；
    - U-27 違反在 A 側：``<prefix>.records.j.mono_ts_ns``（A 側壞掉表示基準不可用，判 INFRA）。
      B 側違反直接記產品 FAIL（``_mono_format_findings``），不在此列。
    """
    prefixes = {f"{prefix}.records.{record}" for record in call_a.tainted_records | call_b.tainted_records}
    prefixes |= {f"{prefix}.records.{record}.mono_ts_ns" for record in call_a.mono_format_bad}
    return frozenset(prefixes)


def _settle_call_rows(rows: list[tuple[dict[str, Any], bool]], guarded: bool) -> list[dict[str, Any]]:
    """N1a-12 第 7 點：根證據不可信時，同一呼叫只回報一筆差異。

    只要有一處獨立差異，就回報一筆 verified 差異（第一個獨立差異）；全部只與根有關，才回報一筆未核實差異。
    根證據可信時（``guarded`` 為假）行為與 N1a 之前相同，逐列回報。
    """
    if not guarded:
        return [row for row, _ in rows]
    for row, root_related in rows:
        if not root_related:
            return [row]
    if not rows:
        return []
    first = rows[0][0]
    first["verified"] = False
    return [first]


# ---------------------------------------------------------------------------
# Stage 3 N1b-1b：欄位層級登記（design-newwork §3.2 F-2～F-8、F-13）
#
# BC 的 ``ab_fields`` 只遮罩已登記的欄位，同一回應的其他葉節點照常比較；整案吸收已移除（F-6）。
# 處理順序（F-3）：R-M8 (a) 完整性驗證 → 正規化（根替換、mappings、volatile、具名轉換、G2）→ 欄位範圍遮罩 → 比較。
# 不能「比較後才略過第一個差異」：``_top_level_differences`` 每個頂層鍵只回報第一個差異，會藏住同一子樹後面的差異。
# 只有 ``kind == "value"`` 的差異能被吸收（F-2）：遮罩只作用在回應內容，argv、rc、call_count、verdict 不經過這裡。
# ---------------------------------------------------------------------------

# 回應裡「這一側沒有該節點」；與 JSON null 分開（present_only_* 兩者都視為缺，F-4）。
_ABSENT = object()
_WAL_RECORD_SHAPE_KEYS = ("payload_b64", "crc32")


@dataclass(frozen=True)
class _ScopePlan:
    """一筆已驗證的欄位範圍（``FieldScope`` 加上它所屬的 change 與索引）。"""

    change: str
    index: int
    cases: frozenset[str]
    commands: tuple[tuple[str, ...], ...] | None
    match: str
    segments: tuple[str, ...]


class _ScopeLedger:
    """一次 ``diff_l15`` 內全部欄位範圍的命中紀錄：``waivers_applied`` 與 ``field_scope_notes`` 由它產生。"""

    def __init__(self, plans: Iterable[_ScopePlan]) -> None:
        self.plans = tuple(plans)
        self._matched: dict[tuple[str, int, str], int] = {}
        self._blocked: set[tuple[str, int]] = set()

    def hit(self, plan: _ScopePlan, case_id: str) -> None:
        key = (plan.change, plan.index, case_id)
        self._matched[key] = self._matched.get(key, 0) + 1

    def blocked(self, plan: _ScopePlan) -> None:
        self._blocked.add((plan.change, plan.index))

    def waivers(self) -> dict[str, list[dict[str, Any]]]:
        """``{case: [{"change", "scope", "matched"}]}``：只列實際遮罩過節點的範圍，依 (change, scope) 排序（F-8）。"""
        by_case: dict[str, list[dict[str, Any]]] = {}
        for (change, index, case_id), matched in sorted(self._matched.items(), key=lambda item: (item[0][2], item[0][0], item[0][1])):
            by_case.setdefault(case_id, []).append({"change": change, "scope": index, "matched": matched})
        return by_case

    def notes(self) -> list[str]:
        """F-8：從未命中的範圍記 ``unused field scope``；F-13：被 WAL 記錄形狀擋下的範圍記 ``cannot waive``。只作診斷。"""
        used = {(change, index) for change, index, _case in self._matched}
        notes: list[str] = []
        for plan in self.plans:
            label = f"{plan.change}[{plan.index}]"
            if (plan.change, plan.index) in self._blocked:
                notes.append(f"field scope cannot waive WAL records: {label}")
            if (plan.change, plan.index) not in used and (plan.change, plan.index) not in self._blocked:
                notes.append(f"unused field scope: {label}")
        return notes


def _scope_plans(changes: Mapping[str, tuple[FieldScope, ...]]) -> list[_ScopePlan]:
    plans: list[_ScopePlan] = []
    for change_id, scopes in sorted(changes.items()):
        for index, scope in enumerate(scopes):
            plans.append(_ScopePlan(
                change=change_id,
                index=index,
                cases=frozenset(scope.cases),
                commands=None if scope.commands is None else tuple(tuple(command) for command in scope.commands),
                match=scope.match,
                segments=tuple(scope.path.split(".")),
            ))
    return plans


def _is_wal_record_shape(node: Any) -> bool:
    """WAL 記錄形狀：同時帶 ``payload_b64`` 與 ``crc32`` 鍵的物件（F-13 執行期；不靠路徑名稱判斷）。"""
    return isinstance(node, Mapping) and all(key in node for key in _WAL_RECORD_SHAPE_KEYS)


def _contains_wal_record(node: Any) -> bool:
    if _is_wal_record_shape(node):
        return True
    if isinstance(node, Mapping):
        return any(_contains_wal_record(child) for child in node.values())
    if isinstance(node, list):
        return any(_contains_wal_record(child) for child in node)
    return False


def _scope_targets(
    segments: Sequence[str], left: Any, right: Any, path: tuple[Any, ...], through_record: bool,
    found: list[tuple[tuple[Any, ...], Any, Any, bool]],
) -> None:
    """依路徑文法同時走兩棵樹，列出範圍涵蓋的每個節點 ``(具體路徑, A 節點, B 節點, 是否經過 WAL 記錄)``。

    ``*`` 只走清單（比對每個索引，較短的一側為 ``_ABSENT``）；字面段只走物件鍵，不比對清單索引。
    任一側的節點在這一層不存在時以 ``_ABSENT`` 代表；兩側都不存在則不產生節點。
    """
    if not segments:
        found.append((path, left, right, through_record))
        return
    head, rest = segments[0], segments[1:]
    through_record = through_record or _is_wal_record_shape(left) or _is_wal_record_shape(right)
    if head == "*":
        list_left = left if isinstance(left, list) else None
        list_right = right if isinstance(right, list) else None
        if list_left is None and list_right is None:
            return
        for index in range(max(len(list_left or ()), len(list_right or ()))):
            child_left = list_left[index] if list_left is not None and index < len(list_left) else _ABSENT
            child_right = list_right[index] if list_right is not None and index < len(list_right) else _ABSENT
            _scope_targets(rest, child_left, child_right, (*path, index), through_record, found)
        return
    map_left = left if isinstance(left, Mapping) else None
    map_right = right if isinstance(right, Mapping) else None
    if map_left is None and map_right is None:
        return
    child_left = map_left[head] if map_left is not None and head in map_left else _ABSENT
    child_right = map_right[head] if map_right is not None and head in map_right else _ABSENT
    if child_left is _ABSENT and child_right is _ABSENT:
        return
    _scope_targets(rest, child_left, child_right, (*path, head), through_record, found)


def _scope_selects(match: str, left: Any, right: Any) -> bool:
    """F-4：``any`` 只要任一側有該節點；``present_only_in_b`` 只在 A 缺（或 null）而 B 有且非 null；``present_only_in_a`` 對稱。"""
    left_has = left is not _ABSENT and left is not None
    right_has = right is not _ABSENT and right is not None
    if match == "any":
        return left is not _ABSENT or right is not _ABSENT
    if match == "present_only_in_b":
        return right_has and not left_has
    if match == "present_only_in_a":
        return left_has and not right_has
    return False


def _delete_path(tree: Any, path: Sequence[Any]) -> None:
    node = tree
    for key in path[:-1]:
        if isinstance(node, dict) and key in node:
            node = node[key]
        elif isinstance(node, list) and isinstance(key, int) and 0 <= key < len(node):
            node = node[key]
        else:
            return
    if isinstance(node, dict) and path[-1] in node:
        del node[path[-1]]


def _scope_command_applies(plan: _ScopePlan, argv_a: Sequence[str], argv_b: Sequence[str]) -> bool:
    """F-5：沒有 ``commands`` 鍵時對全部呼叫生效；有時（含空清單，等於沒有任何前綴可符合）兩側的邏輯 argv 都必須以其中一個前綴開頭。"""
    if plan.commands is None:
        return True
    return all(
        any(tuple(tokens[:len(prefix)]) == prefix for prefix in plan.commands)
        for tokens in (argv_a, argv_b)
    )


def _apply_field_scopes(
    left: Any, right: Any, plans: Sequence[_ScopePlan], ledger: _ScopeLedger, case_id: str,
) -> tuple[Any, Any]:
    """F-3 第 3 步：對一個呼叫的兩側已正規化回應套用適用的欄位範圍，回傳遮罩後的兩棵新樹。

    - 所有範圍的命中位置都先在**未遮罩**的樹上算完，最後才一次移除聯集：多個 BC 的範圍重疊同一路徑時都算命中（F-7）。
    - 被遮罩的節點從兩側整個移除（``present_only_*`` 在兩側都移除）；其餘葉節點不動。
    - F-13：命中節點的子樹含 WAL 記錄形狀，或路徑穿過 WAL 記錄形狀的物件時，這個遮罩不生效、不計命中，差異照常產生，
      該範圍記 ``cannot waive``。
    - 路徑最後一段是 ``*``（清單元素）的位置不處理：移除元素會移動索引，等於 drop_elements（12-12 裁決第 1 項不做）。
    """
    left = _copy_json(left)
    right = _copy_json(right)
    masked: set[tuple[Any, ...]] = set()
    for plan in plans:
        targets: list[tuple[tuple[Any, ...], Any, Any, bool]] = []
        _scope_targets(plan.segments, left, right, (), False, targets)
        for path, node_left, node_right, through_record in targets:
            if not path or isinstance(path[-1], int) or not _scope_selects(plan.match, node_left, node_right):
                continue
            if through_record or _contains_wal_record(node_left) or _contains_wal_record(node_right):
                ledger.blocked(plan)
                continue
            ledger.hit(plan, case_id)
            masked.add(path)
    for path in sorted(masked, key=len):
        _delete_path(left, path)
        _delete_path(right, path)
    return left, right


def _top_level_differences(left: Any, right: Any, path: str) -> list[str]:
    """回傳各頂層欄位的第一個差異路徑，保留同一回應內彼此獨立的差異。"""
    if isinstance(left, Mapping) and isinstance(right, Mapping):
        found: list[str] = []
        for key in sorted(set(left) | set(right), key=str):
            child_path = f"{path}.{key}"
            if key not in left or key not in right:
                found.append(child_path)
                continue
            child = _first_difference(left[key], right[key], child_path)
            if child is not None:
                found.append(child)
        return found
    difference = _first_difference(left, right, path)
    return [difference] if difference is not None else []


def _aggregate_verdict(runs: Sequence[_Run]) -> str:
    values = {run.verdict or "MISSING" for run in runs}
    if not values:
        return "MISSING"
    for value in ("FAIL", _INSUFFICIENT, "MISSING"):
        if value in values:
            return value
    if values == {"PASS"}:
        return "PASS"
    return "|".join(sorted(values))


def _failure_reason(run: _Run) -> str:
    if run.reason:
        return run.reason
    return ""


def _collect_failures_and_safety(
    runs_by_side: Mapping[str, Mapping[str, Sequence[_Run]]],
    required_case_ids: set[str],
) -> tuple[list[dict[str, str]], list[dict[str, Any]], list[dict[str, Any]], list[str]]:
    baseline_failures: list[dict[str, str]] = []
    product_failures: list[dict[str, str]] = []
    unverified_failures: list[dict[str, Any]] = []
    safety: list[str] = []
    for side, label in (("a", "A"), ("b", "B")):
        for case_id, runs in sorted(runs_by_side[side].items()):
            for run in runs:
                failure_records = list(run.failure_records)
                if not failure_records and run.failure_ref:
                    failure_records.append({
                        "source_ref": run.failure_ref,
                        "reason": run.failure_reason or _failure_reason(run),
                        "verified": run.failure_verified,
                    })
                for failure in failure_records:
                    failure_ref = failure.get("source_ref")
                    if not isinstance(failure_ref, str) or not failure_ref:
                        continue
                    row = {
                        "side": side,
                        "case": case_id,
                        "source_ref": failure_ref,
                        "reason": str(failure.get("reason") or _failure_reason(run)),
                    }
                    if failure.get("verified") is True:
                        if side == "a":
                            baseline_failures.append(row)
                        elif case_id in required_case_ids:
                            product_failures.append(row)
                        else:
                            problem = f"unverified failure source: {failure_ref}"
                            _add_problem(run.problems, problem)
                            unverified_failures.append({
                                **row,
                                "problems": list(dict.fromkeys([*run.problems, "FAIL case is not in required_case_ids"])),
                            })
                    else:
                        problem = f"unverified failure source: {failure_ref}"
                        _add_problem(run.problems, problem)
                        unverified_failures.append({
                            **row,
                            "problems": list(dict.fromkeys(run.problems)),
                        })

                for invariant_failure in run.invariant_failures:
                    verified = run.identity_verified and run.case_identity_verified
                    if run.runner != "bridge":
                        verified = verified and "source/invariant-evidence.json" in run.verified_sources
                    token = f"{label}:{case_id}:{invariant_failure['id']}"
                    if verified:
                        if token not in safety:
                            safety.append(token)
                    else:
                        _add_problem(run.problems, "invariant FAIL source identity unverified")
                        _add_problem(run.problems, f"unverified invariant failure source: {invariant_failure['source_ref']}")
                        unverified_failures.append({
                            "side": side,
                            "case": case_id,
                            "source_ref": invariant_failure["source_ref"],
                            "reason": invariant_failure["reason"],
                            "problems": list(dict.fromkeys(run.problems)),
                        })
                for invariant_failure in run.unverified_invariant_failures:
                    _add_problem(
                        run.problems,
                        f"unverified invariant failure source: {invariant_failure['source_ref']}",
                    )
                    unverified_failures.append({
                        "side": side,
                        "case": case_id,
                        "source_ref": invariant_failure["source_ref"],
                        "reason": invariant_failure["reason"],
                        "problems": list(dict.fromkeys(run.problems)) or ["invariant source mismatch"],
                    })
    return baseline_failures, product_failures, unverified_failures, safety


def _run_pair_key(run: _Run) -> tuple[str, str]:
    return (run.runner, run.run_index)


def _pair_problems(
    a_runs: Sequence[_Run], b_runs: Sequence[_Run], problems: dict[str, list[str]], case_id: str,
) -> list[tuple[_Run, _Run]]:
    a_by_key = {_run_pair_key(run): run for run in a_runs}
    b_by_key = {_run_pair_key(run): run for run in b_runs}
    pairs: list[tuple[_Run, _Run]] = []
    for runner, index in sorted(set(a_by_key) | set(b_by_key), key=lambda item: (_run_key(item[1]), item[0])):
        key = (runner, index)
        if key not in a_by_key:
            _add_problem(problems["a"], f"missing corresponding run: {case_id}/{runner}/{index}")
        elif key not in b_by_key:
            _add_problem(problems["b"], f"missing corresponding run: {case_id}/{runner}/{index}")
        else:
            pairs.append((a_by_key[key], b_by_key[key]))
    return pairs


def _difference(
    run_a: _Run,
    run_b: _Run,
    case_id: str,
    path: str,
    kind: str,
    case_changes: Mapping[str, str],
    source_a: str | None,
    source_b: str | None,
) -> dict[str, Any]:
    if kind == "verdict":
        source_a_verified = _verdict_source_verified(run_a, source_a)
        source_b_verified = _verdict_source_verified(run_b, source_b)
        cli_pair_verified = True
    else:
        cli_a = _nested(run_a.artifacts, "cli", "sha256")
        cli_b = _nested(run_b.artifacts, "cli", "sha256")
        cli_pair_verified = _valid_sha256(cli_a) and _valid_sha256(cli_b) and cli_a == cli_b
        if kind in _COLLECTION_KINDS:
            source_a_verified = _collection_verified(run_a, kind)
            source_b_verified = _collection_verified(run_b, kind)
        else:
            source_a_verified = _call_source_verified(run_a, source_a)
            source_b_verified = _call_source_verified(run_b, source_b)
    return {
        "case": case_id,
        "path": path,
        "kind": kind,
        "registered_change": case_changes.get(case_id),
        "source_refs": {"a": source_a, "b": source_b},
        "verified": (
            run_a.identity_verified
            and run_a.case_identity_verified
            and run_b.identity_verified
            and run_b.case_identity_verified
            and source_a_verified
            and source_b_verified
            and cli_pair_verified
        ),
    }


def _collection_verified(run: _Run, kind: str) -> bool:
    """集合級差異的來源是否可信：整份呼叫紀錄都已核實。

    終態 multiset 另須命令關聯成立（BR-F7），而且 submit／status 列都有完整的 JSON 回應：逾時、空輸出或非 JSON 回應的列
    本來就讓該側 integrity=false，由它推得的終態不能當成已核實的產品差異。
    """
    if kind != _KIND_OUTCOME_MULTISET:
        return run.cli_collection_verified
    return run.cli_collection_verified and run.lineage_verified and all(
        _usable_response(call) is not None for call in run.op_view
        if call.op is not None and call.op.kind in (_OP_SUBMIT, _OP_STATUS)
    )


def _call_source_verified(run: _Run, source_ref: str | None) -> bool:
    """確認差分引用的 CLI 觀測來源已由該 run 的原始 hash 清單核實。"""
    if not isinstance(source_ref, str) or not source_ref:
        return False
    return source_ref in run.verified_cli_lines


def _verdict_source_verified(run: _Run, source_ref: str | None) -> bool:
    """核對 verdict 差異實際引用的 comparison 或原始 L1 結果列。"""
    if not isinstance(source_ref, str) or not source_ref:
        return False
    if run.runner == "bridge":
        if run.verdict not in _VALID_VERDICTS:
            return False  # 證據不足不是產品判定，不得成為已核實的 verdict 差異
        if source_ref == run.report_ref:
            return run.report_fail_verified
    expected_prefix = run.path.relative_to(run.report_root).as_posix() + "/"
    if not source_ref.startswith(expected_prefix):
        return False
    relative = source_ref[len(expected_prefix):]
    if run.runner == "bridge":
        return (
            relative == _BRIDGE_COMPARISON
            and (
                "comparison.json" not in run.declared_sources
                or "comparison.json" in run.verified_sources
            )
        )
    match = re.fullmatch(r"source/l1-results\.json#results\[([0-9]+)\]", relative)
    return bool(
        match
        and int(match.group(1)) in run.verified_l1_result_indices
        and "source/l1-results.json" in run.verified_sources
    )


def _normalized_calls(
    calls: Iterable[_Call], normalizer: _SideNormalizer, rules: Mapping[str, Any],
) -> list[tuple[tuple[str, ...], Any]]:
    """依 ``calls`` 的順序正規化一側的 argv 與回應（尚未套用 G2）；argv 先於同一呼叫的回應，讓 consistent 編號依首次出現順序。"""
    normalized: list[tuple[tuple[str, ...], Any]] = []
    for call in calls:
        argv = normalizer.argv(call.argv)
        response = None
        if call.response_valid:
            response = normalizer.response(
                _call_response(call, rules), _logical_tokens(call.argv), tainted=call.tainted_records,
            )
        normalized.append((argv, response))
    return normalized


def _expected_value_is_valid(field: str, value: Any) -> bool:
    if field in {"last_tx_at", "last_probe_at"}:
        return valid_date_time(value)
    if field in {"attached_real_path", "vtty"}:
        return isinstance(value, str) and bool(value.strip())
    if field == "rx_bytes_last_10s":
        return isinstance(value, int) and not isinstance(value, bool) and value >= 0
    return ((isinstance(value, int) and not isinstance(value, bool) and value >= 0)
            or (isinstance(value, float) and math.isfinite(value) and value >= 0))


def _same_session(left: Any, right: Any) -> bool:
    return (isinstance(left, Mapping) and isinstance(right, Mapping)
            and all(isinstance(left.get(key), str) and bool(left[key]) and left[key] == right.get(key)
                    for key in ("session_id", "com", "state")))


def _expected_argv_matches(call_a: _Call, call_b: _Call, *, bridge_template_matched: bool) -> bool:
    """BC-43：沿用已核對的 bridge 模板，只允許 detach 的動態 client ID 不同。"""
    a, b = _logical_tokens(call_a.argv), _logical_tokens(call_b.argv)
    if a == b:
        return True
    if not (bridge_template_matched and call_a.op is not None and call_b.op is not None
            and call_a.op.op_id == call_b.op.op_id and a[:2] == b[:2] == ["session", "console-detach"]
            and len(a) == len(b)):
        return False
    ta, tb = list(call_a.op.template), list(call_b.op.template)
    if len(ta) != len(a) or len(tb) != len(b):
        return False
    positions = [i + 1 for i, token in enumerate(a[:-1]) if token == "--client-id"]
    if len(positions) != 1:
        return False
    i = positions[0]
    if not (isinstance(ta[i], str) and ta[i] == tb[i]
            and re.fullmatch(r"\{[^{}]+\.client_id\}", ta[i]) and a[i] and b[i]):
        return False
    # 固定參數、selector 與其他動態參數仍須逐字相同，不能只憑模板放過。
    return a[:i] == b[:i] and a[i + 1:] == b[i + 1:]


def _paired_expected_differences(
    left: Any, right: Any, call_a: _Call, call_b: _Call, rules: Mapping[str, Any], case_id: str,
    *, bridge_template_matched: bool = False,
) -> tuple[Any, Any]:
    """先核對原始雙側形狀，再只刪除符合具名方向的葉；不改原始觀測證據。"""
    a, b = call_a.response, call_b.response
    if not (isinstance(a, Mapping) and isinstance(b, Mapping)
            and isinstance(left, Mapping) and isinstance(right, Mapping)):
        return left, right
    left, right = _copy_json(left), _copy_json(right)
    if (_logical_argv(call_a.argv) == _logical_argv(call_b.argv)
            and _b11_rule_applies(call_a, rules) and _b11_rule_applies(call_b, rules)
            and _b11_foreign_holders_is_safe(a, rules) and _b11_foreign_holders_is_safe(b, rules)):
        key = rules[_B11_RULE_KEY]["key"]
        left.pop(key, None)
        right.pop(key, None)
    if rules.get("_comparison_mode") == "bb" or not _expected_argv_matches(
        call_a, call_b, bridge_template_matched=bridge_template_matched,
    ):
        return left, right
    for entry in rules.get("expected_differences", []):
        if (case_id not in entry["cases"] or _logical_tokens(call_a.argv)[:2] not in entry["commands"]
                or not call_a.response_valid or not call_b.response_valid
                or isinstance(call_a.rc, bool) or isinstance(call_b.rc, bool)):
            continue
        kind = entry["kind"]
        if kind == "bc44_rejected_session_added":
            # BC-44：只接受原本就被拒的同一錯誤；session 必須指向原命令的 selector。
            tokens = _logical_tokens(call_b.argv)
            selectors = [token.split("=", 1)[1] for token in tokens if token.startswith("--selector=")]
            selectors += [tokens[i + 1] for i, token in enumerate(tokens[:-1]) if token == "--selector"]
            session = b.get("session")
            if (call_a.rc == call_b.rc == 2 and a.get("ok") is False and b.get("ok") is False
                    and a.get("error_code") == b.get("error_code")
                    and a.get("error_code") in {"CMD_TOO_LONG", "CMD_CONTAINS_NEWLINE"}
                    and "session" not in a and valid_session_snapshot(session)
                    and all(isinstance(session.get(key), str) and session[key] for key in ("session_id", "com", "state"))
                    and len(selectors) == 1 and selectors[0] in {session["session_id"], session["com"]}):
                right.pop("session", None)
            continue
        submit_activity = kind == "bc43_activity_null_to_value" and entry["commands"] == [["cmd", "submit"]]
        successful = (not submit_activity and call_a.rc == call_b.rc == 0
                      and a.get("ok") is True and b.get("ok") is True)
        quiet_reject = (submit_activity
                        and call_a.rc == call_b.rc == 2 and a.get("ok") is False and b.get("ok") is False
                        and a.get("error_code") == b.get("error_code") == "AUTOBOOT_QUIET")
        if not (successful or quiet_reject):
            continue
        if _logical_tokens(call_a.argv)[:2] == ["session", "list"]:
            if not (isinstance(a.get("sessions"), list) and isinstance(b.get("sessions"), list)
                    and len(a["sessions"]) == len(b["sessions"])):
                continue
            sessions = zip(a["sessions"], b["sessions"], left["sessions"], right["sessions"], strict=True)
        elif "session" in a and "session" in b:
            sessions = [(a["session"], b["session"], left["session"], right["session"])]
        else:
            continue
        for sa, sb, na, nb in sessions:
            if not _same_session(sa, sb):
                continue
            if kind != "bc43_activity_null_to_value" and sa["state"] != "ATTACHING":
                continue
            for field in entry["fields"]:
                if field not in sa or field not in sb:
                    continue
                if kind == "bc43_console_zero_to_one":
                    allowed = type(sa[field]) is int and type(sb[field]) is int and sa[field] == 0 and sb[field] == 1
                else:
                    allowed = sa[field] is None and _expected_value_is_valid(field, sb[field])
                if allowed:
                    na.pop(field, None)
                    nb.pop(field, None)
    return left, right


def _masked_pair(
    left: Any, right: Any, call_a: _Call, call_b: _Call,
    scopes: Sequence[_ScopePlan], ledger: _ScopeLedger | None, case_id: str,
    rules: Mapping[str, Any] | None = None,
    *, bridge_template_matched: bool = False,
) -> tuple[Any, Any]:
    """F-3 第 3 步：對一對呼叫套用適用的欄位範圍；沒有適用的範圍時原樣回傳。"""
    if rules is not None:
        left, right = _paired_expected_differences(
            left, right, call_a, call_b, rules, case_id, bridge_template_matched=bridge_template_matched,
        )
    if not scopes or ledger is None:
        return left, right
    tokens_a, tokens_b = _logical_tokens(call_a.argv), _logical_tokens(call_b.argv)
    applicable = [
        plan for plan in scopes if case_id in plan.cases and _scope_command_applies(plan, tokens_a, tokens_b)
    ]
    return _apply_field_scopes(left, right, applicable, ledger, case_id) if applicable else (left, right)


class _BridgeSide:
    """一側 bridge run 的比較視圖（BR-F2、BR-F3）：折疊排序後的呼叫、正規化結果，以及遮罩後的回應。"""

    def __init__(self, run: _Run, rules: Mapping[str, Any]) -> None:
        placeholder = rules.get("instance_root_placeholder", "<ROOT>")
        self.run = run
        self._argv_plan = _RootPlan(run.instance_roots, (), placeholder)
        normalizer = _SideNormalizer(
            rules, argv_plan=self._argv_plan, value_plan=_RootPlan(run.instance_roots[:1], (), placeholder),
            release_manifest=run.release_manifest,
        )
        self.argv: dict[str, tuple[str, ...]] = {}
        # 起始為正規化後的回應；每對呼叫比較時換成遮罩後的樹，最後由 ``outcomes`` 收進 multiset。
        self.trees: dict[str, Any] = {}
        for call, (argv, tree) in zip(run.op_view, _normalized_calls(run.op_view, normalizer, rules), strict=True):
            self.argv[call.source_ref] = argv
            self.trees[call.source_ref] = tree
        # {op_id: (非輪詢呼叫, {poll.key: 折疊後留下的那筆})}
        self.ops: dict[str, tuple[list[_Call], dict[str, _Call]]] = {}
        for call in run.op_view:
            if call.op is None:
                continue
            plain, polls = self.ops.setdefault(call.op.op_id, ([], {}))
            if call.op.poll_key is None:
                plain.append(call)
            else:
                polls[call.op.poll_key] = call

    def template(self, call: _Call) -> list[Any]:
        """BR-N1：代入前的 argv 模板，只做實例根替換；不套 ``argv_value_options``，模板引用不同變數就是差異。"""
        tokens = call.op.template if call.op is not None else ()
        return [self._argv_plan.value(token) if isinstance(token, str) else token for token in tokens]

    def observes_parallel(self, call: _Call) -> bool:
        """這一列是 parallel 內某個 submit 的有效狀態觀測（它的終態五欄由 multiset 比較）。"""
        if call.op is None or call.op.kind != _OP_STATUS or not self.run.lineage_verified:
            return False
        source = self.run.command_sources.get(call.op.cmd_ref or "")
        return source is not None and source.op is not None and source.op.parent is not None and (
            _is_command_observation(call)
        )

    def mask_unpaired(
        self, call: _Call, scopes: Sequence[_ScopePlan], ledger: _ScopeLedger | None, case_id: str,
    ) -> None:
        """另一側沒有對應呼叫的列：只套用 ``match: any`` 的範圍（``present_only_*`` 要有另一側的節點才能判斷）。"""
        ref = call.source_ref
        scopes = [plan for plan in scopes if plan.match == "any"]
        self.trees[ref] = _masked_pair(self.trees[ref], None, call, call, scopes, ledger, case_id)[0]

    def outcomes(self) -> dict[str, list[dict[str, Any]]]:
        return _parallel_outcomes(self.run, lambda call: self.trees.get(call.source_ref))


def _compare_bridge_calls(
    run_a: _Run,
    run_b: _Run,
    *,
    rules: Mapping[str, Any],
    case_changes: Mapping[str, str],
    scopes: Sequence[_ScopePlan],
    ledger: _ScopeLedger | None,
) -> list[dict[str, Any]]:
    """BR-F2～F7、BR-N1：依 ``op_id`` 配對兩側折疊後的呼叫；bridge 沒有宣告根，不適用 N1a-12 的根證據規則。

    差異路徑：``op[<op_id>].call[k]…``（非輪詢的第 k 筆）、``op[<op_id>].poll[<key>]…``（輪詢留下的那筆）、
    ``op[<op_id>].call_count``、``op[<op_id>].poll[<key>].presence``、``parallel[<parent>].outcome_multiset``。
    """
    case_id = run_a.case_id
    side_a, side_b = _BridgeSide(run_a, rules), _BridgeSide(run_b, rules)
    differences: list[dict[str, Any]] = []

    def report(path: str, kind: str, call_a: _Call | None, call_b: _Call | None) -> dict[str, Any]:
        row = _difference(
            run_a, run_b, case_id, path, kind, case_changes,
            call_a.source_ref if call_a is not None else None, call_b.source_ref if call_b is not None else None,
        )
        differences.append(row)
        return row

    def compare(prefix: str, call_a: _Call, call_b: _Call) -> None:
        same_template = _canonical(side_a.template(call_a)) == _canonical(side_b.template(call_b))
        if not same_template:
            report(f"{prefix}.argv", "argv", call_a, call_b)
        if call_a.rc != call_b.rc:
            report(f"{prefix}.rc", "rc", call_a, call_b)
        if not (call_a.response_valid and call_b.response_valid):
            return
        # G2 以模板是否相同取代「兩側 argv 相等」；命令前綴仍看代入後的 argv。
        call_rules = (
            _rules_for_calls(rules, side_a.argv[call_a.source_ref], side_b.argv[call_b.source_ref], root_related=True)
            if same_template else {**rules, "g2_set_paths": []}
        )
        left, right = _masked_pair(
            _apply_g2(side_a.trees[call_a.source_ref], call_rules),
            _apply_g2(side_b.trees[call_b.source_ref], call_rules),
            call_a, call_b, scopes, ledger, case_id, rules, bridge_template_matched=same_template,
        )
        side_a.trees[call_a.source_ref], side_b.trees[call_b.source_ref] = left, right
        untrusted = _untrusted_record_paths(call_a, call_b, prefix)
        outcome_paths = [("command", name) for name in _OUTCOME_FIELDS]
        if side_a.observes_parallel(call_a) and side_b.observes_parallel(call_b):
            # BR-F7：只有兩側都是有效觀測時，終態五欄才移出逐 op 比較；一側查詢失敗時整筆照比。
            left, right = _copy_json(left), _copy_json(right)
            for path in outcome_paths:
                _delete_path(left, path)
                _delete_path(right, path)
        elif not (run_a.lineage_verified and run_b.lineage_verified) and any(
            op is not None and (op.kind == _OP_STATUS or not op.lineage_valid) for op in (call_a.op, call_b.op)
        ):
            # 關聯不成立時分不出終態五欄的差異是不是 parallel 競態：照報，但不得核實。關聯欄位不合格的列（``kind`` 已清成
            # None）可能就是 status 列；兩側用同一份產生端，漏標通常兩側一起漏，所以不能只看 ``kind``。
            untrusted |= {f"{prefix}.{'.'.join(path)}" for path in outcome_paths}
        if not untrusted:
            for path in _top_level_differences(left, right, prefix):
                report(path, "value", call_a, call_b)
            return
        for path, not_verifiable in _guarded_value_rows(
            left, right, prefix, lambda path, _pair: _under_any(path, untrusted),
        ):
            row = report(path, "value", call_a, call_b)
            if not_verifiable:
                row["verified"] = False

    for op_id in dict.fromkeys([*side_a.ops, *side_b.ops]):
        plain_a, polls_a = side_a.ops.get(op_id, ([], {}))
        plain_b, polls_b = side_b.ops.get(op_id, ([], {}))
        shared = min(len(plain_a), len(plain_b))
        unpaired = [*((side_a, call) for call in plain_a[shared:]), *((side_b, call) for call in plain_b[shared:])]
        if unpaired:
            report(
                f"op[{op_id}].call_count", _KIND_CALL_COUNT,
                plain_a[shared] if len(plain_a) > shared else None, plain_b[shared] if len(plain_b) > shared else None,
            )
        for index in range(shared):
            compare(f"op[{op_id}].call[{index}]", plain_a[index], plain_b[index])
        for key in dict.fromkeys([*polls_a, *polls_b]):
            call_a, call_b = polls_a.get(key), polls_b.get(key)
            if call_a is not None and call_b is not None:
                compare(f"op[{op_id}].poll[{key}]", call_a, call_b)
                continue
            report(f"op[{op_id}].poll[{key}].presence", _KIND_POLL_PRESENCE, call_a, call_b)
            unpaired += [(side, call) for side, call in ((side_a, call_a), (side_b, call_b)) if call is not None]
        for side, call in unpaired:
            side.mask_unpaired(call, scopes, ledger, case_id)

    outcomes_a, outcomes_b = side_a.outcomes(), side_b.outcomes()
    for parent in dict.fromkeys([*outcomes_a, *outcomes_b]):
        if sorted(map(_canonical, outcomes_a.get(parent, ()))) != sorted(map(_canonical, outcomes_b.get(parent, ()))):
            differences.append(_difference(
                run_a, run_b, case_id, f"parallel[{parent}].outcome_multiset", _KIND_OUTCOME_MULTISET, case_changes,
                run_a.ref(_BRIDGE_CLI), run_b.ref(_BRIDGE_CLI),
            ))
    return differences


def _compare_run_pair(
    run_a: _Run,
    run_b: _Run,
    *,
    rules: Mapping[str, Any],
    case_changes: Mapping[str, str],
    compare_calls: bool = True,
    scopes: Sequence[_ScopePlan] = (),
    ledger: _ScopeLedger | None = None,
) -> list[dict[str, Any]]:
    """逐呼叫比較一對 run；bridge 依 op 配對（``_compare_bridge_calls``），其他 runner 依呼叫順序。

    兩側 roots 文件都已知、label 集合相同、全部合法時（不可信字面值 U 為空），行為與 N1a 之前的可信路徑完全相同。
    否則（N1a-12）兩側的根占位符不對稱或根證據缺失：``argv``／``value`` 的差異若與根有關（遮罩比較，見
    ``_mask_related``）就標為未核實；其餘差異維持原判。同一呼叫只要有一處獨立差異就回報一筆 verified 差異，
    全部與根有關才回報一筆未核實差異。根證據異常的一側完整性必為假，所以不會因此放行成 PASS。

    N1b-1a：正規化依 F-3 第 2 步套用 mappings、volatile、具名轉換與 identity_values；落在 R-M8 (a) 不通過的記錄、
    或 A 側 U-27 違反欄位上的值差異不得核實。``compare_calls`` 為假（verdict-only 案，V-4）時只比 verdict。

    N1b-1b：``scopes`` 是 absolute_only BC 的欄位範圍；對每個呼叫的兩側回應，在正規化與 G2 之後、比較之前遮罩（F-3）。
    ``case_changes`` 在這裡只含 ``diff`` BC 的案（F-6：absolute_only 的 ``case_ids`` 不再整案吸收）。
    """
    differences: list[dict[str, Any]] = []
    case_id = run_a.case_id
    side_a, side_b = _pair_side_roots(run_a, run_b)
    guarded = _roots_untrusted(side_a, side_b)
    if run_a.verdict != run_b.verdict:
        differences.append(_difference(
            run_a, run_b, case_id, "comparison.verdict", "verdict", case_changes,
            run_a.verdict_ref or run_a.ref("comparison.json"),
            run_b.verdict_ref or run_b.ref("comparison.json"),
        ))
    if not compare_calls:
        return differences
    if run_a.runner == "bridge":
        differences.extend(_compare_bridge_calls(
            run_a, run_b, rules=rules, case_changes=case_changes, scopes=scopes, ledger=ledger,
        ))
        return differences
    placeholder = rules.get("instance_root_placeholder", "<ROOT>")

    def plans(run: _Run, side: _SideRoots) -> tuple[_RootPlan, _RootPlan]:
        # argv 的每個 token 替換全部推導根；回應的字串值只替換第一個推導根（既有行為）。
        argv_plan = _RootPlan(run.instance_roots, side.trusted, placeholder, side.untrusted, track=guarded)
        value_plan = _RootPlan(
            run.instance_roots[:1], side.trusted, placeholder, side.untrusted, track=guarded,
        )
        return argv_plan, value_plan

    argv_plan_a, value_plan_a = plans(run_a, side_a)
    argv_plan_b, value_plan_b = plans(run_b, side_b)
    normalized_a = _normalized_calls(run_a.calls, _SideNormalizer(
        rules, argv_plan=argv_plan_a, value_plan=value_plan_a, release_manifest=run_a.release_manifest, track=guarded,
    ), rules)
    normalized_b = _normalized_calls(run_b.calls, _SideNormalizer(
        rules, argv_plan=argv_plan_b, value_plan=value_plan_b, release_manifest=run_b.release_manifest, track=guarded,
    ), rules)
    left_logical = [argv for argv, _response in normalized_a]
    right_logical = [argv for argv, _response in normalized_b]
    argv_related = _leaf_related(side_a, argv_plan_a, side_b, argv_plan_b)
    value_related = _leaf_related(side_a, value_plan_a, side_b, value_plan_b)

    paired_count = min(len(run_a.calls), len(run_b.calls))
    for index in range(paired_count, max(len(run_a.calls), len(run_b.calls))):
        call_a = run_a.calls[index] if index < len(run_a.calls) else None
        call_b = run_b.calls[index] if index < len(run_b.calls) else None
        differences.append(_difference(
            run_a, run_b, case_id, f"call[{index}]", "call_count", case_changes,
            call_a.source_ref if call_a is not None else None,
            call_b.source_ref if call_b is not None else None,
        ))

    for index in range(paired_count):
        call_a = run_a.calls[index]
        call_b = run_b.calls[index]
        # (差異列, 是否只與根有關)；rc 與其他 kind 一律是獨立差異（N1a-12 第 6 點）。
        rows: list[tuple[dict[str, Any], bool]] = []
        argv_root_related = False
        if left_logical[index] != right_logical[index]:
            argv_root_related = guarded and _argv_root_related(left_logical[index], right_logical[index], argv_related)
            rows.append((
                _difference(
                    run_a, run_b, case_id, f"call[{index}].argv", "argv", case_changes,
                    call_a.source_ref, call_b.source_ref,
                ),
                argv_root_related,
            ))
        # T-2：逾時列記為 rc=None、timed_out=True；只有一側逾時時是已核實的 rc 差異。
        if (call_a.rc, call_a.timed_out) != (call_b.rc, call_b.timed_out):
            rows.append((
                _difference(
                    run_a, run_b, case_id, f"call[{index}].rc", "rc", case_changes,
                    call_a.source_ref, call_b.source_ref,
                ),
                False,
            ))
        if call_a.response_valid and call_b.response_valid:
            call_rules = _rules_for_calls(
                rules, left_logical[index], right_logical[index], root_related=argv_root_related,
            )
            left = _apply_g2(normalized_a[index][1], call_rules)
            right = _apply_g2(normalized_b[index][1], call_rules)
            left, right = _masked_pair(left, right, call_a, call_b, scopes, ledger, case_id, rules)
            untrusted_paths = _untrusted_record_paths(call_a, call_b, f"call[{index}]")

            def dependent(path: str, pair: Any, untrusted_paths: frozenset[str] = untrusted_paths) -> bool:
                if _under_any(path, untrusted_paths):
                    return True
                return guarded and pair is not None and value_related(pair[0], pair[1])

            if guarded or untrusted_paths:
                value_rows = _guarded_value_rows(left, right, f"call[{index}]", dependent)
            else:
                value_rows = [(item, False) for item in _top_level_differences(left, right, f"call[{index}]")]
            for value_path, not_verifiable in value_rows:
                row = _difference(
                    run_a, run_b, case_id, value_path, "value", case_changes,
                    call_a.source_ref, call_b.source_ref,
                )
                if not_verifiable and not guarded:
                    # 根證據可信時逐列回報；落在不可信 WAL 記錄內的差異不得核實（R-M8 (a)、U-27 A 側）。
                    row["verified"] = False
                rows.append((row, not_verifiable))
        differences.extend(_settle_call_rows(rows, guarded))
    return differences


def _load_side(report_root: Path, verdict_only: Iterable[str] = ()) -> dict[str, list[_Run]]:
    verdict_only_cases = frozenset(verdict_only)
    loaded: dict[str, list[_Run]] = {}
    for case_id, paths in load_case_runs(report_root).items():
        loaded[case_id] = [
            _load_run(case_id, path, report_root, verdict_only=case_id in verdict_only_cases) for path in paths
        ]
    return loaded


def _executed(runs: Sequence[_Run]) -> list[_Run]:
    """NA 紀錄以外的 run（實際執行過的結果）。"""
    return [run for run in runs if run.na_record is None]


# 一側一案在本段的處置（DP-10、EL-6）：交給引擎、寫 NA 紀錄、或屬其他地點的段（「不屬本段」）。
_KIND_RUN = "run"
_KIND_NA = "na"
_KIND_ELSEWHERE = "elsewhere"


def _na_record_valid(run: _Run, code: str, disposition_sha256: str, expected_runner: str | None) -> bool:
    """DP-6：v2 紀錄恰為規定的鍵與值、run 目錄只有 runner-observation.json；runner 等於該案 suite 對應的 runner，
    處置碼等於處置表該列、``disposition_sha256`` 等於本次讀到的處置檔。v1 紀錄一律不合法。"""
    document = run.na_record
    if document is None or expected_runner is None:
        return False
    marker = document.get("not_applicable")
    run_index = document.get("run_index")
    return (
        set(document) == _NOT_APPLICABLE_RECORD_KEYS
        and document.get("schema_version") == _NOT_APPLICABLE_SCHEMA
        and document.get("case_id") == run.case_id
        and document.get("runner") == run.runner == expected_runner
        and type(run_index) is int and run_index == 1 and run.run_index == "1"
        and document.get("verdict") == _NOT_APPLICABLE_VERDICT
        and isinstance(marker, Mapping)
        and set(marker) == _NOT_APPLICABLE_MARKER_KEYS
        and marker.get("disposition") == code
        and marker.get("disposition_sha256") == disposition_sha256
        and run.na_entries == (_RUNNER_OBSERVATION,)
    )


def _classify_side(
    side: str,
    runs_by_case: Mapping[str, Sequence[_Run]],
    kinds: Mapping[str, str],
    na_codes: Mapping[str, str],
    disposition_sha256: str | None,
    case_runners: Mapping[str, str],
    locations: Mapping[str, str],
    problems: list[str],
) -> tuple[dict[str, str], dict[str, list[_Run]]]:
    """DP-6、DP-10、EL-6：依本段處置判定一側的 run；回傳（被接受的 NA 紀錄 ``{case: 處置碼}``, 計入的 run）。

    - 處置規定本側不跑（``na``）的案出現已執行結果，或 NA 紀錄的 run 目錄另有 daemon 身分列（ID-4）
      → ``disposition violated: <side> <case> executed``，該結果不計入；
    - 處置規定本側不跑的案，NA 紀錄不合法 → ``not-applicable record invalid: <case>``；
    - 交給引擎的案（或本次不要求的案）出現 NA 紀錄 → ``unlisted not-applicable: <side> <case>``；
    - 屬於其他地點的案在本段出現任何證據 → ``execution location mismatch: <side> <case> registered <地點>``，不計入；
    - 交給引擎或規定寫 NA 的案在本側完全沒有 run → 既有的 ``missing required case``（由呼叫端記錄）。
    沒有處置表（``disposition_sha256`` 為 ``None``）時不接受任何 NA 紀錄。
    """
    accepted: dict[str, str] = {}
    counted: dict[str, list[_Run]] = {}
    for case_id, runs in sorted(runs_by_case.items()):
        na_runs = [run for run in runs if run.na_record is not None]
        executed = _executed(runs)
        kind = kinds.get(case_id)
        if kind == _KIND_ELSEWHERE:
            if runs:
                _add_problem(
                    problems,
                    f"execution location mismatch: {side} {case_id} registered {locations.get(case_id, '?')}",
                )
            continue
        if kind == _KIND_NA:
            code = na_codes[case_id]
            started = any(run.na_daemon_identity for run in na_runs)
            if executed or started:
                # DP-10 反向守門：處置規定不跑的（側, 案）出現執行證據（引擎結果或 daemon 身分列），不計入。
                _add_problem(problems, f"disposition violated: {side} {case_id} executed")
            if na_runs and not all(
                disposition_sha256 is not None
                and _na_record_valid(run, code, disposition_sha256, case_runners.get(case_id))
                for run in na_runs
            ):
                _add_problem(problems, f"not-applicable record invalid: {case_id}")
            elif na_runs and not executed and not started:
                accepted[case_id] = code
            continue
        if na_runs:
            _add_problem(problems, f"unlisted not-applicable: {side} {case_id}")
        if executed:
            counted[case_id] = executed
    return accepted, counted


def _b_release_revision(runs_b: Mapping[str, Sequence[_Run]]) -> str | None:
    """DP-12：B 側已核實 release manifest 的 ``git_revision``（本段計入的 B 側 run 全體唯一值）。

    沒有任何已核實的 B 側 release manifest、各 run 的值不一致、或任一值不是 40 碼小寫 hex → ``None``（判不符）。
    逐筆先驗型別與格式再收進集合：值可能是不可雜湊的 ``list``／``dict``（審查 STAGE3-d0b54f7-1）。
    """
    revisions: set[str] = set()
    for case_runs in runs_b.values():
        for run in case_runs:
            if run.release_manifest is None:
                continue
            revision = run.release_manifest.get("git_revision")
            if not isinstance(revision, str) or _GIT_REVISION_RE.fullmatch(revision) is None:
                return None
            revisions.add(revision)
    if len(revisions) != 1:
        return None
    return next(iter(revisions))


def _source_build_problem(run: _Run, components: Sequence[str], b_revision: str | None) -> bool:
    """DP-12：受測元件為 ``source_commit_build`` 的 run，``source/source-build.json`` 中**每一筆** dev bundle 的
    ``git_revision`` 都必須等於 **B** 側已核實 release manifest 的 ``git_revision``（``b_revision``；兩側都與 B 比，
    不是與本側自己的 manifest 比）。

    同一元件可有多筆（``update_bundles`` 產生新舊兩個 bundle；編排者 2026-12-22 裁定），每個登記的元件至少要有一筆；
    ``manifest_path`` 不得重複。B 側沒有已核實的 revision、本 run 未核實自己的 release manifest、缺檔、未核實、
    任一筆不符或形狀不符 → 回傳 True。
    """
    if _SOURCE_BUILD_RELATIVE not in run.verified_sources or run.release_manifest is None:
        return True
    revision = b_revision
    if not isinstance(revision, str) or _GIT_REVISION_RE.fullmatch(revision) is None:
        return True
    try:
        document = json.loads(_read_bytes(run.path / _SOURCE_BUILD_RELATIVE).decode("utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError, RecursionError):
        return True
    if not isinstance(document, Mapping) or set(document) != {"schema_version", "bundles"}:
        return True
    bundles = document.get("bundles")
    if document.get("schema_version") != _SOURCE_BUILD_SCHEMA or not isinstance(bundles, list) or not bundles:
        return True
    recorded: set[str] = set()
    manifest_paths: set[str] = set()
    for bundle in bundles:
        if (
            not isinstance(bundle, Mapping)
            or set(bundle) != {"component", "manifest_path", "bundle_manifest_sha256", "git_revision"}
            or bundle.get("component") not in _disposition.ARTIFACT_COMPONENTS
            or not _nonempty_string(bundle.get("manifest_path"))
            or bundle["manifest_path"] in manifest_paths
            or not _valid_sha256(bundle.get("bundle_manifest_sha256"))
            or bundle.get("git_revision") != revision
        ):
            return True
        recorded.add(bundle["component"])
        manifest_paths.add(bundle["manifest_path"])
    return any(component not in recorded for component in components)


def _mono_format_findings(
    side: str,
    run: _Run,
    required_case_ids: set[str],
    problems: Mapping[str, list[str]],
    product_failures: list[dict[str, str]],
    unverified_failures: list[dict[str, Any]],
) -> None:
    """U-27（編排者裁定 2026-12-12 第 2 項）：一側一個已執行 run 的 log tail-raw 記錄 ``mono_ts_ns`` 格式違反。

    逐側、逐 run 判定，不依賴 A/B 配對（第 1 輪審查 STAGE3-0bdcffa-1：A 側 NA、配對失敗等不配對的情境
    也不得漏掉 B 側違反）。
    A 側違反表示基準不可用：記 A 側完整性問題（INFRA），配對時該欄位的值差異不得核實（``_untrusted_record_paths``）。
    B 側違反是產品輸出不合契約：來源已核實時記產品 FAIL（不經 BC 吸收）；來源未核實時記未核實 FAIL 與完整性問題。
    """
    for index, call in enumerate(run.calls):
        for record_index in call.mono_format_bad:
            reason = f"wal record format: {run.case_id} call[{index}].records[{record_index}] mono_ts_ns"
            if side == "a":
                _add_problem(problems["a"], reason)
                continue
            row = {"side": "b", "case": run.case_id, "source_ref": call.source_ref, "reason": reason}
            verified = (
                run.identity_verified
                and run.case_identity_verified
                and call.source_verified
                and run.case_id in required_case_ids
            )
            if verified:
                if row not in product_failures:
                    product_failures.append(row)
                continue
            _add_problem(problems["b"], f"unverified failure source: {call.source_ref}")
            unverified_failures.append({**row, "problems": list(dict.fromkeys([*run.problems, reason]))})


def diff_l15(
    a_dir: Path,
    b_dir: Path,
    *,
    registered: Mapping[str, str],
    case_changes: Mapping[str, str],
    required_case_ids: set[str],
    rules_path: Path,
    mode: str = "ab",
    disposition: "_disposition.DispositionTable | None" = None,
    exit_id: str | None = None,
    platform: str | None = None,
    execution_location: str | None = None,
    case_runners: Mapping[str, str] | None = None,
    frozen_manifest: Any = None,
    frozen_cases: Mapping[str, Mapping[str, Any]] | None = None,
) -> dict[str, Any]:
    """比較 A/B 報告；完整性、產品 FAIL 與安全 FAIL 同時收集。

    ``disposition``（Stage 3 機制設計 r4 DP-7）：``tools.stage3.disposition`` 讀出的處置表；以 ``(exit_id, platform)``
    取該出口的處置子集，取代舊的 ``l15_case_scope ∩ required_case_ids``。``required_case_ids`` 必須落在該子集內。
    ``execution_location``（EL-6；缺值為 EL-1）：本段的執行地點；交給引擎的列限於登記在本地點者，屬於其他地點的
    （列, 側）列在輸出的 ``not_in_segment``（不屬本段：不是缺證據，也不是違規）。單段輸出不代表出口 verdict，出口
    verdict 由 ``ab_verdict.assemble_exit`` 組合各段後算出。沒有處置表時不授予任何 NA／VERDICT_ONLY 例外（嚴格模式）。
    輸出帶本段的 ``execution_location``、``exit_item_id`` 與 ``platform``（後兩者在嚴格模式為 ``None``），組合時核對。
    ``case_runners``（DP-6）：``{case: runner}``，NA 紀錄的 runner 必須等於它；缺值時由 repo 的
    ``tests/acceptance/cases.yaml`` 經 suite 對應算出。

    ``frozen_manifest``（A/B runner 的接法，DP-1、DP-7）：run manifest；處置只取自其 ``m.tools`` 凍結的處置檔，經唯一
    loader ``disposition.load_frozen`` 讀出，出口、平台與 ``execution_location`` 取自 manifest，NA 紀錄的 runner 依
    ``frozen_cases``（``ab_manifest.required_cases`` 的 ``{case: cases.yaml 列}``）算出。manifest 沒有凍結處置檔時
    不授予任何 NA／VERDICT_ONLY 例外（嚴格模式，也不採用 manifest 宣告的地點）。不得與 ``disposition``、``exit_id``、
    ``platform``、``execution_location``、``case_runners`` 同時指定；凍結的處置檔讀不到或不合規 → 比較器錯誤。

    ``mode``（design-newwork §4.2 NA-13）：``"ab"`` 為正式驗收（T6 不傳此參數）；``"bb"`` 只供 G1 的 B 對 B 量測，
    處置一律依 B 側計畫（NA_A 兩次都執行）、``registered`` 必須為空且 ``case_changes`` 不得帶欄位範圍，輸出交給 ``combine`` 一律判 INFRA_ERROR。

    ``case_changes``（N1b-1b，§3.1）：只有 ``ab_verdict.CaseChanges`` 的 ``field_scopes`` 會被讀取；plain Mapping 視為沒有欄位範圍
    （fail closed，差異保留為未登記差異）。``registered_change`` 只指派給 ``diff`` BC 的案（F-6）；absolute_only BC 的差異
    只有被欄位範圍遮罩的部分被吸收，輸出的 ``waivers_applied`` 記錄各範圍的命中數（F-8）。
    """
    if not isinstance(mode, str) or mode not in _DIFF_MODES:
        raise _harness("mode 必須是 ab 或 bb")
    if not isinstance(registered, Mapping) or not all(isinstance(key, str) and isinstance(value, str) for key, value in registered.items()):
        raise _harness("registered 必須為字串對映")
    if not isinstance(case_changes, Mapping) or not all(isinstance(key, str) and isinstance(value, str) for key, value in case_changes.items()):
        raise _harness("case_changes 必須為字串對映")
    if mode == "bb" and registered:
        # NA-13：BC 描述的是 A→B 的行為變更，B 對 B 量測不得套用。
        raise _harness("bb 模式不得帶 registered 行為變更")
    field_scopes = case_changes.field_scopes if isinstance(case_changes, CaseChanges) else {}
    if not isinstance(field_scopes, Mapping) or not all(
        isinstance(change, str) and isinstance(items, tuple) and all(isinstance(item, FieldScope) for item in items)
        for change, items in field_scopes.items()
    ):
        raise _harness("case_changes.field_scopes 結構不符")
    if mode == "bb" and field_scopes:
        # NA-13（N1b-1a SPEC-GAP 2 的裁定）：欄位範圍同屬 BC 的 A→B 行為變更，B 對 B 量測不得套用。
        raise _harness("bb 模式不得帶欄位範圍")
    if not isinstance(required_case_ids, set) or not all(isinstance(case, str) and case for case in required_case_ids):
        raise _harness("required_case_ids 必須為非空字串集合")
    try:
        a_root = Path(a_dir).resolve()
        b_root = Path(b_dir).resolve()
        rules_file = Path(rules_path)
    except (TypeError, ValueError, OSError) as exc:
        raise _harness(f"A/B 報告或規則路徑無效：{exc}") from exc
    if a_root == b_root or a_root in b_root.parents or b_root in a_root.parents:
        raise _harness("A、B 報告目錄相同或互為祖先")
    if frozen_manifest is not None:
        if any(value is not None for value in (disposition, exit_id, platform, execution_location, case_runners)):
            raise _harness("frozen_manifest 不得與 disposition／exit_id／platform／execution_location／case_runners 同時指定")
        if frozen_cases is not None and not isinstance(frozen_cases, Mapping):
            raise _harness("frozen_cases 必須是 {case: cases.yaml 列} 的映射")
        # DP-1、DP-7：處置只取自 m.tools 凍結的處置檔，經唯一 loader 讀出；沒有凍結時不授予任何 NA／VERDICT_ONLY 例外。
        try:
            disposition = _disposition.load_frozen(frozen_manifest)
        except _disposition.DispositionError as exc:
            raise _harness(f"凍結的處置檔無效：{type(exc).__name__}") from exc
        if disposition is not None:
            exit_id = frozen_manifest.exit_item_id
            platform = frozen_manifest.platform
            execution_location = frozen_manifest.execution_location
            if frozen_cases is not None:
                # DP-6：NA 紀錄的 runner 依凍結的 case 列核對。
                case_runners = _disposition.runner_by_case(list(frozen_cases.values()))
    elif frozen_cases is not None:
        raise _harness("frozen_cases 只能與 frozen_manifest 一起使用")
    if disposition is not None:
        if not isinstance(disposition, _disposition.DispositionTable):
            raise _harness("disposition 必須是 tools.stage3.disposition 讀出的處置表")
        if not isinstance(exit_id, str) or not exit_id or not isinstance(platform, str) or not platform:
            raise _harness("帶處置表時必須指定 exit_id 與 platform")
    elif exit_id is not None or platform is not None:
        raise _harness("exit_id／platform 只能與處置表一起使用")
    try:
        location = _disposition.check_engine_location(execution_location)
    except _disposition.DispositionError as exc:
        raise _harness(str(exc)) from exc
    if disposition is None and location != _disposition.DEFAULT_LOCATION:
        raise _harness("分段執行（execution_location）需要處置表")
    rules, rules_raw = _load_rules_bytes(rules_file)
    rules = {**rules, "_comparison_mode": mode}

    # DP-7、DP-10、EL-6：每側每個 required 案在本段的處置（交給引擎、寫 NA 紀錄、或屬其他地點）。
    kinds: dict[str, dict[str, str]] = {"a": {}, "b": {}}
    na_codes: dict[str, dict[str, str]] = {"a": {}, "b": {}}
    locations: dict[str, str] = {}
    verdict_only_cases: frozenset[str] = frozenset()
    verdict_only_load: dict[str, frozenset[str]] = {"a": frozenset(), "b": frozenset()}
    source_built: dict[str, tuple[str, ...]] = {}
    disposition_sha256: str | None = None
    runners: Mapping[str, str] = {}
    if disposition is not None:
        exit_rows = disposition.exit_rows(exit_id, platform)  # type: ignore[arg-type]
        if not exit_rows:
            raise _harness(f"處置表沒有這個（出口, 平台）：{exit_id} {platform}")
        outside = sorted(required_case_ids - set(exit_rows))
        if outside:
            raise _harness(f"required_case_ids 含處置表該出口沒有的案：{outside}")
        disposition_sha256 = disposition.sha256
        for side in ("a", "b"):
            # NA-13：B 對 B 量測兩次都依 B 側計畫（NA_A 兩次都執行）。
            plan = _disposition.execution_plan(
                disposition, exit_id, platform, "b" if mode == "bb" else side, location,  # type: ignore[arg-type]
            )
            run_ids = set(plan.run_ids)
            for case_id in required_case_ids:
                if case_id in run_ids:
                    kinds[side][case_id] = _KIND_RUN
                elif case_id in plan.na_rows:
                    kinds[side][case_id] = _KIND_NA
                    na_codes[side][case_id] = plan.na_rows[case_id]
                else:
                    kinds[side][case_id] = _KIND_ELSEWHERE
            # DP-8：NA_A 的 B 側（交給引擎者）以 verdict-only 載入；VO 案兩側都是。
            verdict_only_load[side] = frozenset(
                case_id for case_id in required_case_ids
                if kinds[side][case_id] == _KIND_RUN
                and exit_rows[case_id].disposition in (_disposition.VERDICT_ONLY, _disposition.NA_A)
            )
        locations = {case_id: exit_rows[case_id].location for case_id in required_case_ids}
        # V-2、V-5：本段兩側都執行的 VERDICT_ONLY 案。
        verdict_only_cases = frozenset(
            case_id for case_id in required_case_ids
            if exit_rows[case_id].disposition == _disposition.VERDICT_ONLY and kinds["b"][case_id] == _KIND_RUN
        )
        source_built = {
            case_id: exit_rows[case_id].source_built_components()
            for case_id in required_case_ids if exit_rows[case_id].source_built_components()
        }
        if any(na_codes[side] for side in ("a", "b")):
            try:
                runners = (
                    dict(case_runners) if case_runners is not None
                    else _disposition.runner_by_case(_DEFAULT_CASES_PATH)
                )
            except (OSError, UnicodeError, yaml.YAMLError, TypeError, ValueError) as exc:
                raise _harness(f"無法取得案例的 runner 對應：{type(exc).__name__}") from exc

    try:
        raw_a = _load_side(a_root, verdict_only_load["a"])
        raw_b = _load_side(b_root, verdict_only_load["b"])
    except OSError as exc:
        raise _harness(f"無法讀取 A/B 報告目錄：{exc}") from exc

    problems: dict[str, list[str]] = {"a": [], "b": []}
    # case_changes 引用的變更 ID 必須存在於 registered；對照表不一致時兩側完整性失敗，不靜默忽略。
    for case_id, change_id in sorted(case_changes.items()):
        if change_id not in registered:
            for side in ("a", "b"):
                _add_problem(problems[side], f"unregistered case change: {case_id} -> {change_id}")
    # F-6：registered_change 只指派給 diff BC 的案；absolute_only BC 的 case_ids 不再整案吸收。
    diff_case_changes = {case: change for case, change in case_changes.items() if registered.get(change) == "diff"}
    # 欄位範圍只屬於 absolute_only 的 BC（F-1）；其他條目帶範圍表示對照表不一致，兩側完整性失敗、不套用。
    plans: list[_ScopePlan] = []
    for change_id in sorted(field_scopes):
        if registered.get(change_id) != "absolute_only":
            for side in ("a", "b"):
                _add_problem(problems[side], f"field scope on non-absolute_only change: {change_id}")
            continue
        plans.extend(_scope_plans({change_id: field_scopes[change_id]}))
    ledger = _ScopeLedger(plans)
    for side, runs_by_case in (("a", raw_a), ("b", raw_b)):
        if not required_case_ids:
            _add_problem(problems[side], "required_case_ids 為空，無法判定完整性")
        for case_id in sorted(required_case_ids):
            if kinds[side].get(case_id) == _KIND_ELSEWHERE:
                continue  # EL-6：不屬本段，不是缺證據
            if not runs_by_case.get(case_id):
                _add_problem(problems[side], f"missing required case: {case_id}")

    # DP-6、DP-10：NA 紀錄只在處置規定本側不跑的案被接受；處置規定不跑的案出現執行證據不計入。
    # NA 案不配對、不進該側 cases。
    not_applicable: dict[str, dict[str, str]] = {}
    counted: dict[str, dict[str, list[_Run]]] = {}
    for side, runs_by_case in (("a", raw_a), ("b", raw_b)):
        not_applicable[side], counted[side] = _classify_side(
            side, runs_by_case, kinds[side], na_codes[side], disposition_sha256, runners, locations, problems[side],
        )
    runs_a, runs_b = counted["a"], counted["b"]
    # V-2：VERDICT_ONLY 案任一側帶 CLI 觀測，表示處置已過時，必須回到擁有者改處置表。
    for side, runs_by_case in (("a", runs_a), ("b", runs_b)):
        for case_id in sorted(verdict_only_cases):
            # DP-9：bridge 案的呼叫紀錄由 func-test 一律落盤，不是處置過時的跡象；它的呼叫本來就不比。
            if any(run.observations_present and run.runner != "bridge" for run in runs_by_case.get(case_id, [])):
                _add_problem(problems[side], f"verdict-only case has cli observations: {side} {case_id}")
    # DP-12：受測元件為 source_commit_build 的案，兩側 dev bundle 的 git_revision 都必須等於 B 側已核實
    # release manifest 的 git_revision（編排者 2026-12-21 裁定第 3 點：依設計原文與 B 比，不是與本側自己的比）。
    b_revision = _b_release_revision(runs_b)
    for runs_by_case in (runs_a, runs_b):
        for case_id, components in sorted(source_built.items()):
            for run in runs_by_case.get(case_id, []):
                if _source_build_problem(run, components, b_revision):
                    _add_problem(run.problems, f"source commit mismatch: {case_id}")

    baseline_failures, product_failures, unverified_failures, safety_violations = _collect_failures_and_safety(
        {"a": runs_a, "b": runs_b}, required_case_ids,
    )
    # U-27：逐側、逐個已執行 run 判定 mono_ts_ns 格式，不依賴 A/B 配對；NA 清單案、配對失敗與 verdict-only 案的
    # 已執行 run 一樣檢查（比照 _collect_failures_and_safety 對逐案 verdict 的收集）。
    for side, runs_by_case in (("a", runs_a), ("b", runs_b)):
        for case_id, case_runs in sorted(runs_by_case.items()):
            for run in _executed(case_runs):
                _mono_format_findings(side, run, required_case_ids, problems, product_failures, unverified_failures)
    differences: list[dict[str, Any]] = []
    cli_pairing: list[dict[str, Any]] = []
    for case_id in sorted(set(runs_a) | set(runs_b)):
        a_runs = runs_a.get(case_id, [])
        b_runs = runs_b.get(case_id, [])
        if (
            any(kinds[side].get(case_id, _KIND_RUN) != _KIND_RUN for side in ("a", "b"))
            or any(run.na_record is not None for run in raw_a.get(case_id, []))
            or any(run.na_record is not None for run in raw_b.get(case_id, []))
        ):
            # 處置規定某側不跑、某側屬其他地點的段，或帶 NA 紀錄的案不做呼叫比較；
            # B 側的絕對判定經 product_failures 進入 combine。
            continue
        pairs = _pair_problems(a_runs, b_runs, problems, case_id)
        for run_a, run_b in pairs:
            cli_a = _nested(run_a.artifacts, "cli", "sha256")
            cli_b = _nested(run_b.artifacts, "cli", "sha256")
            cli_match = cli_a == cli_b if _valid_sha256(cli_a) and _valid_sha256(cli_b) else None
            cli_pairing.append({
                "case": case_id,
                "runner": run_a.runner,
                "run_index": run_a.run_index,
                "matched": cli_match,
                "source_refs": {
                    "a": run_a.ref("manifest.json" if run_a.runner == "bridge" else "runner-observation.json"),
                    "b": run_b.ref("manifest.json" if run_b.runner == "bridge" else "runner-observation.json"),
                },
            })
            if cli_match is False:
                _add_problem(problems["b"], "artifact identity mismatch: artifacts.cli.sha256")
                _add_problem(run_b.problems, "artifact identity mismatch: artifacts.cli.sha256")
            # N1a-5：兩側宣告根的 label 集合不同 → 證據不可比（harness 問題，不是產品差異），兩側都記。
            labels_differ = (
                run_a.runner in _ROOTS_RUNNERS
                and run_a.declared_labels is not None
                and run_b.declared_labels is not None
                and run_a.declared_labels != run_b.declared_labels
            )
            if labels_differ:
                for side in ("a", "b"):
                    _add_problem(problems[side], f"instance root labels differ: {case_id}")
            # 根證據不可信（任一側未知、兩側 label 不同或有不合法項目）時，只由根造成的差異（argv、value）
            # 不得核實為產品 FAIL，改由完整性問題判 INFRA；獨立差異維持原判（N1a-12）。
            # verdict-only 案（V-4）只比 verdict，不比呼叫。
            compare_calls = case_id not in verdict_only_cases
            if run_a.runner == "bridge" and (not compare_calls or run_a.report_only_fail or run_b.report_only_fail):
                # DP-9、BR-A1：bridge 的 VERDICT_ONLY 案每側各自依報告判定；可核對的 FAIL 沒有比較檔時也不做呼叫配對
                # （中途失敗的 run 呼叫本來就少）。FAIL 已由逐側紀錄保住，不需要 verdict 差異。
                continue
            pair_differences = _compare_run_pair(
                run_a, run_b, rules=rules, case_changes=diff_case_changes, compare_calls=compare_calls,
                scopes=plans, ledger=ledger,
            )
            differences.extend(pair_differences)

    for side, runs_by_case in (("a", runs_a), ("b", runs_b)):
        for case_runs in runs_by_case.values():
            for run in case_runs:
                for issue in run.problems:
                    _add_problem(problems[side], issue)

    integrity = {"a": not problems["a"], "b": not problems["b"]}
    a_cases = {case_id: _aggregate_verdict(case_runs) for case_id, case_runs in sorted(runs_a.items()) if case_runs}
    b_cases = {case_id: _aggregate_verdict(case_runs) for case_id, case_runs in sorted(runs_b.items()) if case_runs}
    ok = (
        integrity["a"]
        and integrity["b"]
        and not safety_violations
        and not differences
        and not product_failures
    )
    return {
        "schema_version": DIFF_SCHEMA,
        "ok": bool(ok),
        # NA-13：比較模式；T6 不傳 mode，正式驗收恆為 "ab"。
        "mode": mode,
        # 整個規則檔的 SHA256，供報告核對。
        "rules_sha256": hashlib.sha256(rules_raw).hexdigest(),
        # DP-1、EL-6：本次讀到的處置檔 SHA256（沒有處置表時為 None）與本段的執行地點。
        "disposition_sha256": disposition_sha256,
        "execution_location": location,
        # DP-4／DP-7：本段的出口與平台（取自收到的參數，凍結時取自 run manifest；沒有處置表的嚴格模式為 None）。
        "exit_item_id": exit_id,
        "platform": platform,
        "integrity": integrity,
        "integrity_problems": {"a": problems["a"], "b": problems["b"]},
        "safety_violations": safety_violations,
        "differences": differences,
        # F-8：{case: [{"change", "scope", "matched"}]}，只列實際遮罩過節點的欄位範圍；沒有欄位範圍時為空 dict。
        "waivers_applied": ledger.waivers(),
        # F-8、F-13：欄位範圍的診斷 note（``unused field scope: <BC>[<i>]``、``field scope cannot waive WAL records: <BC>[<i>]``）；
        # 只作說明，不影響判定。
        "field_scope_notes": ledger.notes(),
        "a_cases": a_cases,
        "b_cases": b_cases,
        # V-5：本段兩側都執行的 VERDICT_ONLY 案（處置子集 ∩ required_case_ids），依 case_id 排序。
        "verdict_only_cases": sorted(verdict_only_cases),
        # DP-6：被接受的 NA 紀錄（{side: {case: 處置碼}}）。
        "not_applicable": {side: dict(sorted(not_applicable[side].items())) for side in ("a", "b")},
        # EL-6：屬於其他地點那一段的（列, 側）（與 required_case_ids 取交集）；不是缺證據，也不是違規。
        "not_in_segment": {
            side: sorted(case_id for case_id, kind in kinds[side].items() if kind == _KIND_ELSEWHERE)
            for side in ("a", "b")
        },
        "baseline_failures": baseline_failures,
        "unverified_failures": unverified_failures,
        "product_failures": product_failures,
        "artifact_identity": [
            {
                "side": side,
                "case": case_id,
                "runner": run.runner,
                "run_index": run.run_index,
                "verified": run.identity_verified,
                "source_ref": run.ref("manifest.json" if run.runner == "bridge" else "source/release-manifest.json"),
            }
            for side, runs_by_case in (("a", runs_a), ("b", runs_b))
            for case_id, case_runs in sorted(runs_by_case.items())
            for run in case_runs
        ],
        "cli_pairing": cli_pairing,
        "case_maps": [
            {
                "side": side,
                "case": case_id,
                "runner": run.runner,
                "path": run.case_map["path"],
                "sha256": run.case_map["sha256"],
            }
            for side, runs_by_case in (("a", runs_a), ("b", runs_b))
            for case_id, case_runs in sorted(runs_by_case.items())
            for run in case_runs
            if run.case_map is not None
        ],
    }


def safety_tokens(report_dir: Path, label: str) -> list[str]:
    """回傳報告內所有安全 invariant FAIL；供後續 runner 共用。"""
    tokens: list[str] = []
    side_runs = _load_side(Path(report_dir).resolve())
    for case_id, runs in sorted(side_runs.items()):
        for run in runs:
            verified = run.identity_verified and run.case_identity_verified
            if run.runner != "bridge":
                verified = verified and "source/invariant-evidence.json" in run.verified_sources
            if not verified:
                continue
            for invariant in run.invariant_failures:
                token = f"{label}:{case_id}:{invariant['id']}"
                if token not in tokens:
                    tokens.append(token)
    return tokens


def collect_side_findings(
    report_dir: Path,
    *,
    side: str,
    required_case_ids: set[str],
    round: int | None = None,
    report_ref: str | None = None,
) -> dict[str, list]:
    """不依賴另一側報告，依 T7 規則收集本側已核實的 FAIL 與安全違規。

    ``round`` 與 ``report_ref`` 必須同時提供或同時省略。提供時只在 FAIL
    來源記錄上加上輪次與相對於 A/B 輸出根目錄的報告路徑；差分器既有輸出
    與判定語意不受影響。
    """
    if not isinstance(side, str) or side not in {"a", "b"}:
        raise _harness("side 必須是小寫 a 或 b")
    if (not isinstance(required_case_ids, set) or not required_case_ids
            or any(not isinstance(case_id, str) or not case_id for case_id in required_case_ids)):
        raise _harness("required_case_ids 必須為非空字串集合")
    if (round is None) != (report_ref is None):
        raise _harness("round 與 report_ref 必須同時提供或同時省略")
    if round is not None:
        if isinstance(round, bool) or not isinstance(round, int) or round <= 0:
            raise _harness("round 必須是正整數")
        if (not isinstance(report_ref, str) or not report_ref or "\\" in report_ref):
            raise _harness("report_ref 必須是相對 POSIX 路徑")
        parsed_ref = PurePosixPath(report_ref)
        if (parsed_ref.is_absolute() or parsed_ref.as_posix() != report_ref
                or any(part in {"", ".", ".."} for part in parsed_ref.parts)):
            raise _harness("report_ref 必須是安全的相對 POSIX 路徑")

    try:
        root = Path(report_dir).resolve()
        runs = _load_side(root)
        sides: dict[str, Mapping[str, Sequence[_Run]]] = {"a": {}, "b": {}}
        sides[side] = runs
        baseline, product, unverified, safety = _collect_failures_and_safety(sides, required_case_ids)
        failures = baseline if side == "a" else product
        if round is not None:
            failures = [{**row, "round": round, "report_ref": report_ref} for row in failures]
            unverified = [{**row, "round": round, "report_ref": report_ref} for row in unverified]
        return {
            "failures": failures,
            "unverified_failures": unverified,
            "safety_violations": safety,
        }
    except HarnessError:
        raise
    except (OSError, TypeError, ValueError, RuntimeError) as exc:
        raise _harness(f"無法收集單側 A/B 證據：{type(exc).__name__}: {exc}") from exc


__all__ = [
    "DIFF_SCHEMA",
    "bridge_outcome_multisets",
    "collect_side_findings",
    "diff_l15",
    "load_case_runs",
    "load_rules",
    "normalize_response",
    "safety_tokens",
]
