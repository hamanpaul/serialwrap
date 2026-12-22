"""Stage 3 D-PR2b（bridge 比較端）紅燈測試用的合成資料與產生端驅動。

依據 Stage 3 機制設計 r5 §2.① DP-9、§2.② BR-F2～F7、BR-R1／R2、BR-I1、BR-A1～A3、BR-N1：

- ``make_pack``／``load_pack``：在 tmp 寫出（或讀入）一側的小型 bundle。A 的 ``entry`` 指向 runtime（python），
  B 的 ``entry`` 指向 launcher（rust）；兩包的 CLI、launcher、runtime、腳本位元組完全相同，只有位置不同。
- ``row``／``rows_bytes``：``cli.ndjson`` 的一列。op 脈絡欄位直接由產生端的 ``cli_client.cli_call_tags`` 組出，
  不另寫一份欄位定義；要製造缺欄或畸形的列，用 ``drop=`` 與覆寫值。
- ``write_case``：寫出一側一案一個 run 的完整證據（run 目錄、``release-manifest.json`` 副本、逐案
  ``func-test-report.json``）。預設值是「乾淨、可核對、``gate_eligible`` 為真的 PASS」，各測試只改一處。
- ``produce``：以 func-test harness 既有的替身 CLI 驅動真的 runner，回傳落盤的 ``cli.ndjson`` 原位元組。

設計沒有定名的介面只在本檔取用一次（``outcome_multisets``、``functest_evidence_module``），
改名時只需改這裡；兩者都在呼叫時才取用，所以尚未實作時是各測試各自失敗，不會讓測試檔收集失敗。
"""
from __future__ import annotations

import contextlib
import copy
import dataclasses
import hashlib
import importlib
import json
import os
import re
import sys
from pathlib import Path
from typing import Any, Callable, Iterable, Iterator, Mapping, Sequence

import pytest

import fakes_ab_diff

REPO_ROOT = Path(__file__).resolve().parents[1]
FUNC_TEST_DIR = REPO_ROOT / "func-test"

CLI_REL = "bin/serialwrap"
LAUNCHER_REL = "bin/serialwrapd"
RUNTIME_REL = "py/bin/python3"
SCRIPT_REL = "py/serialwrapd.py"
MANIFEST_NAME = "release-manifest.json"
REPORT_NAME = "func-test-report.json"

_FILES = {
    CLI_REL: "#!/bin/sh\n# 兩包共用的 CLI 位元組\n".encode("utf-8"),
    LAUNCHER_REL: "#!/bin/sh\n# 兩包共用的 launcher 位元組\n".encode("utf-8"),
    RUNTIME_REL: b"\x7fELF-shared-runtime\n",
    SCRIPT_REL: "# 兩包共用的 serialwrapd 腳本\n".encode("utf-8"),
}
_ENTRY = {"a": [RUNTIME_REL, "-I", "-B", SCRIPT_REL], "b": [LAUNCHER_REL]}
IMPLEMENTATION = {"a": "python", "b": "rust"}

TREE_SHA = {"bundle_tree_sha256": "a" * 64, "runtime_tree_sha256": "b" * 64}


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# ---------------------------------------------------------------- 一側的 bundle


@dataclasses.dataclass(frozen=True)
class Pack:
    """一側的 bundle：已解析的根目錄、release manifest 與其原位元組。"""

    side: str
    root: Path
    manifest: dict[str, Any]
    manifest_bytes: bytes

    def path(self, rel: str) -> Path:
        return Path(os.path.realpath(self.root / rel))

    def with_manifest(self, mutate: Callable[[dict[str, Any]], None]) -> "Pack":
        """深拷貝 manifest 後只改一處，並重算位元組（SHA 隨之更新）；bundle 內的檔案不動。"""
        manifest = copy.deepcopy(self.manifest)
        mutate(manifest)
        return dataclasses.replace(self, manifest=manifest, manifest_bytes=_json_bytes(manifest))


def _json_bytes(value: Any) -> bytes:
    return fakes_ab_diff._json_bytes(value)


def make_pack(root: Path, side: str, *, cli_bytes: bytes | None = None, code_fingerprint: str | None = None) -> Pack:
    """寫出一側的 bundle；``cli_bytes`` 供與既有 bundle 配對時讓兩側 CLI SHA 相同。"""
    files = dict(_FILES)
    if cli_bytes is not None:
        files[CLI_REL] = cli_bytes
    root = Path(root)
    for rel, data in files.items():
        (root / rel).parent.mkdir(parents=True, exist_ok=True)
        (root / rel).write_bytes(data)
    daemon: dict[str, Any] = {
        "implementation": IMPLEMENTATION[side],
        "version": "0.5.1",
        "git_revision": "0" * 40,
        "entry": list(_ENTRY[side]),
        "launcher": {"path": LAUNCHER_REL, "sha256": sha256(files[LAUNCHER_REL])},
        "runtime": {"path": RUNTIME_REL, "python_version": "3.12.0", "sha256": sha256(files[RUNTIME_REL])},
    }
    if code_fingerprint is not None:
        daemon["code_fingerprint"] = code_fingerprint
    manifest = {
        "schema_version": 1,
        "bundle_version": "0.5.1",
        "stage": "2",
        "git_revision": "0" * 40,
        "components": {
            "cli": {"implementation": "rust", "version": "0.5.1", "path": CLI_REL, "sha256": sha256(files[CLI_REL])},
            "daemon": daemon,
        },
    }
    data = _json_bytes(manifest)
    (root / MANIFEST_NAME).write_bytes(data)
    return load_pack(root, side)


def load_pack(root: Path, side: str) -> Pack:
    """讀入既有 bundle（例如 suite adapter 測試的 side.bundle_dir）。"""
    root = Path(os.path.realpath(root))
    data = (root / MANIFEST_NAME).read_bytes()
    return Pack(side=side, root=root, manifest=json.loads(data.decode("utf-8")), manifest_bytes=data)


def packs(base: Path, **fingerprints: str) -> dict[str, Pack]:
    """兩側的 bundle；``a=``／``b=`` 可指定各側宣告的 code_fingerprint。"""
    return {
        side: make_pack(Path(base) / f"pack-{side}", side, code_fingerprint=fingerprints.get(side)) for side in ("a", "b")
    }


def live(pack: Pack, *, image_rel: str | None = None, argv: Sequence[str] | None = None) -> dict[str, Any]:
    """與 ``realhw.deployed_content.live_daemon`` 同形的一筆量測；預設為本側 entry 所指的元件與 argv。"""
    entry = pack.manifest["components"]["daemon"].get("entry") or [LAUNCHER_REL]
    image = pack.path(entry[0] if image_rel is None else image_rel)
    if argv is None:
        argv = [str(image), *(str(pack.path(item)) if item.endswith(".py") else item for item in entry[1:])]
    return {
        "pid": 4242,
        "image_path": str(image),
        "image_sha256": sha256(image.read_bytes()),
        "argv": list(argv),
        "in_install": True,
        "error": None,
    }


# ---------------------------------------------------------------- cli.ndjson 的列


def _func_test_module(name: str) -> Any:
    if str(FUNC_TEST_DIR) not in sys.path:
        sys.path.insert(0, str(FUNC_TEST_DIR))
    return importlib.import_module(name)


def row(
    op_id: str,
    argv: Sequence[str],
    response: Mapping[str, Any],
    *,
    parent: str | None = None,
    poll: tuple[str, int, bool] | None = None,
    template: Sequence[str] | None = None,
    drop: Iterable[str] = (),
    **overrides: Any,
) -> dict[str, Any]:
    """一次呼叫的落盤列。``poll`` 為 ``(key, attempt, final)``；``drop`` 移除欄位，其他 keyword 直接覆寫欄位值。

    ``op_id`` 形如 ``s003-wait_command_done``；步驟索引與動作由它拆出，與產生端的命名一致。
    ``argv`` 是 runner 層 argv（不含執行檔與 endpoint 參數，寫檔時才補上）。
    """
    matched = re.fullmatch(r"s(\d+)-(\w+)", op_id)
    assert matched is not None, op_id
    tags = _func_test_module("lib.cli_client").cli_call_tags(
        list(argv),
        op_id=op_id,
        parent_op_id=parent,
        step_index=int(matched.group(1)),
        action=matched.group(2),
        poll=None if poll is None else {"key": poll[0], "attempt": poll[1]},
        argv_template=None if template is None else list(template),
    )
    if poll is not None:
        tags["poll"]["final"] = poll[2]
    if tags["op_kind"] == "submit":
        tags["cmd_origin"] = response.get("cmd_id") if response.get("ok") else None
    rc = 0 if response.get("ok") else 1
    value = {
        **tags,
        "argv": list(argv),
        "rc": rc,
        "stdout": json.dumps(response, ensure_ascii=False, sort_keys=True),
        "stderr": "",
        "response": {**response, "_rc": rc},
        **overrides,
    }
    for key in drop:
        del value[key]
    return value


def rows_bytes(rows: Iterable[Mapping[str, Any]], side: str) -> bytes:
    """依清單順序配上遞增的 ``mono_start_ns``，並補上本側的執行檔與 socket 參數。"""
    lines = []
    for index, item in enumerate(rows):
        full = {"mono_start_ns": (index + 1) * 1_000_000, **item}
        full["argv"] = ["serialwrap", "--socket", f"/tmp/sw-dpr2b-{side}/sw.sock", *item["argv"]]
        lines.append(_json_bytes(full))
    return b"".join(lines)


# ---------------------------------------------------------------- 一個 run 的完整證據


def write_case(
    report_dir: Path,
    case_id: str,
    pack: Pack,
    rows: Iterable[Mapping[str, Any]] | bytes,
    *,
    verdict: str = "PASS",
    comparison: str | None = "PASS",
    run_index: int = 0,
    result: Mapping[str, Any] | None = None,
    live_rows: Sequence[Mapping[str, Any]] | None = None,
    deployed: Mapping[str, Mapping[str, Any]] | None = None,
    manifest_copy: bytes | None = None,
    root_report: bool = False,
) -> Path:
    """寫出一個 bridge run 與其逐案報告，回傳 run 目錄。

    - ``verdict``：報告的 verdict；``gate_eligible`` 只有 PASS 時為真（與產生端一致）。
    - ``comparison``：``comparison.json`` 的 verdict；``None`` 表示沒有這個檔。
    - ``result``：覆寫報告該 run 的 result 欄位（例如 ``evidence_dir``、``gate_eligible``）。
    - ``deployed``：``{"start": {...}, "end": {...}}`` 覆寫 ``deployed_content`` 的欄位。
    - ``manifest_copy``：覆寫 ``release-manifest.json`` 副本的位元組（manifest 內宣告的 SHA 不變）。
    - ``root_report``：報告寫在 ``report_dir`` 根目錄（adapter 移動之前的位置），預設寫在該案目錄。
    """
    report_dir = Path(report_dir)
    declared_sha = sha256(pack.manifest_bytes)
    daemon_sha = sha256(pack.path(LAUNCHER_REL).read_bytes())
    run_dir = fakes_ab_diff.write_run(
        report_dir, case_id, side=pack.side, runner="bridge", run_index=run_index,
        verdict="PASS" if comparison is None else comparison, calls=[],
        missing=("comparison.json",) if comparison is None else (),
        functest_report=False,  # 逐案報告由本函式依 ``result``／``root_report`` 自己寫
        artifact_overrides={
            "cli": {"sha256": sha256(pack.path(CLI_REL).read_bytes())},
            "daemon": {
                "implementation": IMPLEMENTATION[pack.side],
                "sha256": None if pack.side == "a" else daemon_sha,
                "tree_sha256": "4" * 64 if pack.side == "a" else None,
            },
            "release_manifest_sha256": declared_sha,
        },
    )
    cli_bytes = rows if isinstance(rows, bytes) else rows_bytes(rows, pack.side)
    (run_dir / "cli.ndjson").write_bytes(cli_bytes)
    (run_dir / MANIFEST_NAME).write_bytes(pack.manifest_bytes if manifest_copy is None else manifest_copy)

    manifest = fakes_ab_diff.read_json(run_dir / "manifest.json")
    manifest["evidence"]["cli_log"]["sha256"] = sha256(cli_bytes)
    content = manifest["artifacts"]["deployed_content"]
    for moment in ("start", "end"):
        content[moment].update(install_dir=str(pack.root), **TREE_SHA)
        content[moment].update((deployed or {}).get(moment, {}))
    content["daemon_live"] = [dict(item) for item in ([live(pack)] if live_rows is None else live_rows)]
    fakes_ab_diff.write_json(run_dir / "manifest.json", manifest)

    report_path = report_dir / REPORT_NAME if root_report else report_dir / case_id / REPORT_NAME
    report = fakes_ab_diff.read_json(report_path) if report_path.is_file() else {
        "schema_version": "func-test-report.v1",
        "started_at": "2026-12-22T00:00:00+00:00",
        "complete": True,
        "modes": {"bridge": {"runs": 0}},
        "independent_cases": 1,
        "results": [],
    }
    report["results"].append({
        "case_id": case_id,
        "mode": "bridge",
        "run_index": run_index,
        "verdict": verdict,
        "message": "OK" if verdict == "PASS" else "步驟失敗（合成）",
        "evidence_dir": str(run_dir.resolve()),
        "comparison_verdict": comparison,
        "gate_eligible": verdict == "PASS",
        "not_applicable_steps": [],
        "na_only_gap": False,
        "harness_diagnostics": [],
        **(result or {}),
    })
    report["modes"]["bridge"]["runs"] = len(report["results"])
    fakes_ab_diff.write_json(report_path, report)
    return run_dir


# ---------------------------------------------------------------- 比較結果的讀法


def _op_of(report_dir: Path, source_ref: Any) -> str | None:
    """差異的 ``source_refs`` 指向 ``<run>/cli.ndjson#L<n>`` 時，回傳該列的 ``op_id``。"""
    matched = re.fullmatch(r"(.+/cli\.ndjson)#L(\d+)", source_ref) if isinstance(source_ref, str) else None
    if matched is None:
        return None
    lines = (Path(report_dir) / matched.group(1)).read_text(encoding="utf-8").splitlines()
    return json.loads(lines[int(matched.group(2)) - 1]).get("op_id")


def difference_ops(result: Mapping[str, Any], a_dir: Path, b_dir: Path) -> list[str | None]:
    """每筆差異歸屬的 op（依兩側來源列的 ``op_id``）；兩側都有來源時必須是同一個 op。"""
    ops = []
    for item in result["differences"]:
        refs = item["source_refs"]
        found = {op for op in (_op_of(a_dir, refs["a"]), _op_of(b_dir, refs["b"])) if op is not None}
        assert len(found) <= 1, f"一筆差異跨了兩個 op：{item}"
        ops.append(found.pop() if found else None)
    return ops


def outcome_multisets(run_dir: Path) -> dict[str, list[dict[str, Any]]]:
    """BR-F7 關聯函式對單一 run 的輸出：``{parent op_id: 終態清單}``；清單依內容排序，順序不具意義。

    設計只規定「對單一 run 回傳 ``{parent: multiset}``」與三種標記的鍵，沒有定名（SPEC-GAP）。
    這裡假設為 ``ab_diff.bridge_outcome_multisets(<run 目錄>)``，終態五欄以完整路徑為鍵，值未經正規化與遮罩。
    """
    module = importlib.import_module("tools.stage3.ab_diff")
    function = getattr(module, "bridge_outcome_multisets", None)
    assert function is not None, "BR-F7 命令關聯尚未實作：tools.stage3.ab_diff.bridge_outcome_multisets 不存在"
    return {
        parent: sorted((dict(item) for item in items), key=lambda item: json.dumps(item, sort_keys=True))
        for parent, items in function(Path(run_dir)).items()
    }


def multiset(*items: Mapping[str, Any]) -> list[dict[str, Any]]:
    """期望值，排序方式與 ``outcome_multisets`` 相同。"""
    return sorted((dict(item) for item in items), key=lambda item: json.dumps(item, sort_keys=True))


def functest_evidence_module() -> Any:
    """「可核對」的唯一規則所在的模組（BR-A1）；尚未建立時由呼叫的測試自己失敗。"""
    return importlib.import_module("tools.stage3.functest_evidence")


@contextlib.contextmanager
def recorded_calls(module: Any) -> Iterator[set[str]]:
    """記錄區塊內執行過的、定義在 ``module`` 檔案裡的函式名稱（不依賴函式叫什麼名字、怎麼被 import）。"""
    seen: set[str] = set()
    filename = os.path.realpath(module.__file__)
    in_module: dict[str, bool] = {}  # 每次函式呼叫都會進 callback，檔名只解析一次

    def profile(frame: Any, event: str, _arg: Any) -> None:
        if event != "call":
            return
        source = frame.f_code.co_filename
        if source not in in_module:
            in_module[source] = os.path.realpath(source) == filename
        if in_module[source]:
            seen.add(frame.f_code.co_name)

    previous = sys.getprofile()
    sys.setprofile(profile)
    try:
        yield seen
    finally:
        sys.setprofile(previous)


# ---------------------------------------------------------------- 命令狀態回應與終態


_DONE_FIELDS = {"status": "done", "error_code": None, "partial": False, "recovery_action": None, "exit_code": 0}
_TIMEOUT_FIELDS = {
    "status": "error", "error_code": "PROMPT_TIMEOUT", "partial": True, "recovery_action": "ctrl_c", "exit_code": None,
}


def _outcome(fields: Mapping[str, Any]) -> dict[str, Any]:
    return {f"command.{key}": value for key, value in fields.items()}


DONE = _outcome(_DONE_FIELDS)
TIMEOUT = _outcome(_TIMEOUT_FIELDS)
UNOBSERVED = {"unobserved": True}


def query_failed(error_code: str) -> dict[str, Any]:
    return {"status_query_failed": True, "error_code": error_code}


def status_reply(cmd_id: str, state: str) -> dict[str, Any]:
    """``cmd status`` 的回應。``state``：``done``／``timeout``（終態）、``accepted``／``running``、``failed:<碼>``。

    終態五欄以外的欄位（``command.command``、``source``、``stdout``）兩側一律相同：它們仍逐 op 比較（BR-F7）。
    """
    if state.startswith("failed:"):
        return {"ok": False, "error_code": state.partition(":")[2]}
    if state in ("done", "timeout"):
        fields = dict(_DONE_FIELDS if state == "done" else _TIMEOUT_FIELDS)
    else:
        fields = {"status": state, "error_code": None, "partial": False, "recovery_action": None, "exit_code": None}
    return {
        "ok": True,
        "command": {"cmd_id": cmd_id, "command": "echo probe", "source": "agent:1", "stdout": "probe\n", **fields},
    }


def submit_argv(agent: int) -> list[str]:
    return ["cmd", "submit", "--selector", "COM0", "--source", f"agent:{agent}", "--cmd", f"echo M_AGENT_{agent}"]


def status_argv(cmd_id: str) -> list[str]:
    return ["cmd", "status", "--cmd-id", cmd_id]


def cancel_argv(cmd_id: str) -> list[str]:
    return ["cmd", "cancel", "--cmd-id", cmd_id]


# ---------------------------------------------------------------- 產生端驅動（T-48、T-48b、T-49）


PARALLEL_OP = "s002-parallel"

# 比較器依執行檔名去掉 argv[0]（``commands`` 前綴才對得上），所以落盤的 CLI 要像正式執行一樣是
# ``…/serialwrap``；路徑刻意不存在，替身萬一漏接也不會執行到真的 CLI。
PRODUCER_CLI = "/nonexistent/sw-bundle/bin/serialwrap"


def produce(tmp_path: Path, steps: list[dict[str, Any]], respond: Callable[[list[str], int], Any]) -> bytes:
    """以 func-test harness 的替身 CLI 驅動真的 runner，回傳落盤的 ``cli.ndjson`` 原位元組。

    只換掉 CLI 子行程、daemon 行程與 console 的 PTY 開啟；步驟執行、parallel 執行緒、輪詢、op 標記與落盤
    都是 ``func-test/runner.py``、``func-test/lib/cli_client.py`` 的程式碼。所有替換在返回前還原。
    """
    import test_functest_harness as harness_tests

    runner = _func_test_module("runner")
    written: list[Any] = []
    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(harness_tests, "_FAKE_CLI", PRODUCER_CLI)
        patch.setattr(runner.ConsoleHandle, "open_fd", lambda self: None)
        patch.setattr(runner, "console_write", lambda handle, data, *, delay_ms=0: written.append(data))
        outcome = harness_tests._run_scripted_case(Path(tmp_path), patch, steps, respond)
        assert outcome.verdict == "PASS", f"產生端情境必須跑完，否則比較端測試沒有意義：{outcome.message}"
        harness_tests._assert_one_row_per_call(outcome, ordered=False)
    expected_writes = sum(
        sub["action"] == "console_write" for step in steps for sub in step.get("steps", [])
    )
    assert len(written) == expected_writes
    (path,) = Path(tmp_path).rglob("cli.ndjson")
    return path.read_bytes()


def _common_reply(argv: list[str]) -> dict[str, Any] | None:
    if argv == ["session", "list"]:
        return {"ok": True, "sessions": [{"com": "COM0", "state": "READY"}]}
    if argv[:2] == ["session", "console-list"]:
        return {"ok": True, "consoles": []}
    if argv[:2] == ["session", "console-attach"]:
        return {"ok": True, "client_id": "con-1", "vtty": "fake-vtty"}
    return None


NEWLINE_SUBMIT = ["cmd", "submit", "--selector", "COM0", "--cmd", "echo a\necho b"]


def contention_run(
    tmp_path: Path, side: str, *, timeouts: Iterable[int] = (), wait: bool = True,
    outside_submit: Mapping[str, Any] | None = None,
) -> bytes:
    """contention-console 形狀：parallel 內 4 個 submit 加 ``console_write``，4 個 ``wait_command_done`` 在外。

    ``timeouts`` 為查到 ``PROMPT_TIMEOUT`` 的 agent；``wait=False`` 為 ha-05 形狀（沒有任何查詢）；
    ``outside_submit`` 給定時，最後加一個 parallel 外的 submit（contention-cli 的 ``reject-nl`` 形狀）並回該回應。
    cmd_id 兩側不同，與實際執行相同。
    """
    late = frozenset(timeouts)
    ids = {agent: f"{side}-cmd-{agent}" for agent in range(1, 5)}

    def respond(argv: list[str], _nth: int) -> dict[str, Any]:
        reply = _common_reply(argv)
        if reply is not None:
            return reply
        if argv == NEWLINE_SUBMIT and outside_submit is not None:
            return dict(outside_submit)
        for agent, cmd_id in ids.items():
            if argv == submit_argv(agent):
                return {"ok": True, "cmd_id": cmd_id, "status": "accepted"}
            if argv == status_argv(cmd_id):
                return status_reply(cmd_id, "timeout" if agent in late else "done")
        raise AssertionError(argv)

    steps: list[dict[str, Any]] = [
        {"action": "wait_ready", "selector": "COM0", "timeout_s": 10.0},
        {"action": "attach_console", "selector": "COM0", "label": "human-con", "save_as": "hc"},
        {"action": "parallel", "steps": [
            *({"action": "cli", "argv": submit_argv(agent), "save_as": f"ag{agent}"} for agent in ids),
            {"action": "console_write", "console_id": "{hc.client_id}", "input_raw": "echo HUMAN_X\r"},
        ]},
    ]
    if wait:
        steps += [
            {"action": "wait_command_done", "cmd_id": f"{{ag{agent}.cmd_id}}", "timeout_s": 10.0} for agent in ids
        ]
    if outside_submit is not None:
        steps.append({"action": "cli", "argv": list(NEWLINE_SUBMIT)})
    return produce(tmp_path, steps, respond)


# wait → status → cancel 三步在 parallel 之後的步驟索引（l15-delayed-reply 的形狀）。
LINEAGE_STEPS = ("wait", "status", "cancel")


def lineage_run(
    tmp_path: Path, side: str, *, states: Mapping[int, Sequence[str]], plan: Mapping[int, Sequence[str]] | None = None,
    cancel_errors: Mapping[int, str] | None = None,
) -> tuple[bytes, dict[tuple[int, str], str]]:
    """T-48b：parallel 內 2 個 submit；parallel 外對每個命令依序 wait、``cmd status``（不帶 expect）、``cmd cancel``。

    ``states[n]`` 是第 n 個命令依序被查詢時的狀態（wait 的輪詢與之後的 ``cmd status`` 共用同一串，見 ``status_reply``）；
    ``plan[n]`` 可減少某個命令的步驟。cancel 的回應帶 ``cmd_id``、不帶 ``command``（G1 的 ``l15-delayed-reply`` 形狀）。
    回傳落盤位元組，以及 ``{(命令, 步驟): op_id}``。
    """
    ids = {number: f"{side}-cmd-{number}" for number in (1, 2)}
    consumed = {number: 0 for number in ids}
    ops: dict[tuple[int, str], str] = {}
    steps: list[dict[str, Any]] = [
        {"action": "wait_ready", "selector": "COM0", "timeout_s": 10.0},
        {"action": "cli", "argv": ["session", "list"]},
        {"action": "parallel", "steps": [
            {"action": "cli", "argv": submit_argv(number), "save_as": f"c{number}"} for number in ids
        ]},
    ]
    for number in ids:
        for kind in (plan or {}).get(number, LINEAGE_STEPS):
            reference = f"{{c{number}.cmd_id}}"
            action = "wait_command_done" if kind == "wait" else "cli"
            ops[(number, kind)] = f"s{len(steps):03d}-{action}"
            if kind == "wait":
                steps.append({"action": action, "cmd_id": reference, "timeout_s": 10.0})
            else:
                steps.append({"action": action, "argv": ["cmd", kind, "--cmd-id", reference]})

    def respond(argv: list[str], nth: int) -> dict[str, Any]:
        reply = _common_reply(argv)
        if reply is not None:
            return reply
        for number, cmd_id in ids.items():
            if argv == submit_argv(number):
                return {"ok": True, "cmd_id": cmd_id, "status": "accepted"}
            if argv == status_argv(cmd_id):
                consumed[number] = nth + 1
                return status_reply(cmd_id, states[number][nth])
            if argv == cancel_argv(cmd_id):
                error = (cancel_errors or {}).get(number, "CMD_NOT_CANCELABLE")
                return {"ok": False, "cmd_id": cmd_id, "error_code": error}
        raise AssertionError(argv)

    data = produce(tmp_path, steps, respond)
    assert consumed == {number: len(states.get(number, ())) for number in ids}, "腳本化狀態必須剛好用完"
    return data, ops
