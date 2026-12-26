# tests/test_stage3_suites_blackbox_producers.py
"""P9-T5B 子 PR 5B-2：contract-blackbox 產生端（第一批紅燈，只覆蓋產生端）。

兩個產生端，皆以子程序驗證，不啟動 daemon、bridge 或 docker：

1. ``tests/resource_report_plugin.py`` 承接凍結 context（2026-12-01 裁決第 5 項，U7／U8）：
   - 設 ``SW_STAGE3_RUN_CONTEXT`` 就驗證，不論有沒有 ``SW_RESOURCE_REPORT``；不 pop env；
   - 驗證失敗 → ``pytest.exit(returncode=2)``，不執行任何案例、不寫報告，且舊報告已被刪除；
   - 通過 → 報告多一個 ``stage3_context: {"sha256": <檔案原位元組 SHA256>, "context": <七欄>}``；
   - 未設 env → 行為與現行逐位元組相同（本檔以「設 env 的報告恰多一個鍵」佐證）。
2. 黑箱 CLI helper 的 ``stage3-cli-observations.v1`` 產生端（``source/cli-observations.ndjson``）：
   - 每行 ``{call_index, argv, rc, stdout}``，``call_index`` 依「開始順序」自 0 連號，且等於行號減 1；
   - 設 env 才寫；未設 env 時 helper 的回傳值與現行相同、不建任何檔；
   - 輪詢呼叫只能由 helper 的**明確參數**排除（``observe=False``），不得依呼叫內容猜測。

本檔由紅燈釘住的、設計文件與裁決「尚未命名」的兩個名稱（見回報）：
``CLI_LOG_ENV``＝``SW_STAGE3_CLI_LOG``（設計 §4.2 建議名）與 helper 參數 ``observe``（設計 U3 選項 B）。

第三批（design-newwork §7.2／§7.3／§7.4）補上產生端的六項定案：開始時取號、完成後依號延後寫出；逾時列
（``timeout:true``）、錯誤列（``error:"<型別名>"``）與行程結束時的 ``incomplete`` 列；flush 後的晚到完成事件丟棄；
紀錄檔已存在則結束碼 2；零呼叫寫 0 位元組檔；參數化變體寫進同一份檔；``observe`` 為 keyword-only。

Stage 3 D-PR3（機制設計 r4 ID-4、ID-7）另加兩段：四條 daemon 啟動路徑寫身分列、``daemon_is_rust()`` 的判定來源；
同樣以子程序執行真正的 harness，daemon 換成只回應 RPC 的替身腳本。
測試台段再加兩段：建置或載入 dev bundle 的 fixture 寫建置紀錄（S-G）、三個 marker 依本側身分判定（ID-7）；以子程序
pytest 載入真正的黑箱 conftest，建置器換成替身。

不碰 ``tests/contract_blackbox/**`` 底下的 nodeid（本檔在 ``tests/`` 根層，不進 ``s3_release_contract`` selector）。
"""
from __future__ import annotations

import contextlib
import hashlib
import json
import os
import signal
import site
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Iterator

import pytest

import fakes_suites as fs
import fakes_suites_blackbox as fb
import stage3_fakes

pytestmark = [pytest.mark.core_portable, pytest.mark.process_rpc]

REPO_ROOT = Path(__file__).resolve().parents[1]
PLUGIN_PATH = REPO_ROOT / "tests" / "resource_report_plugin.py"
SCHEMA_PATH = REPO_ROOT / "tests" / "acceptance" / "l1_results.schema.json"
L15_SCHEMA_PATH = REPO_ROOT / "tests" / "acceptance" / "l15_manifest.schema.json"

CONTEXT_ENV = "SW_STAGE3_RUN_CONTEXT"
REPORT_ENV = "SW_RESOURCE_REPORT"
CLI_LOG_ENV = "SW_STAGE3_CLI_LOG"  # 設計 §4.2 建議名；由本檔紅燈釘住

CONTEXT = {
    "candidate_round_id": "0" * 31 + "1",
    "rc_tag": "v1.0.0-rc.1",
    "platform": "linux",
    "archive_sha256": "a" * 64,
    "artifact_id": "b" * 64,
    "required_cases_sha256": "c" * 64,
    "run_id": "test-l1-5-linux",
}

# 子程序一律由乾淨 env 起算：外層（例如 Windows CI）可能已設 SW_RESOURCE_REPORT，
# 巢狀 pytest 繼承後會刪掉外層報告；A/B 選擇器與 context／CLI log 也不得穿透。
_SCRUBBED_ENV = (
    REPORT_ENV, CONTEXT_ENV, CLI_LOG_ENV, "PYTHONPATH",
    "SERIALWRAP_CLI_EXE", "SERIALWRAP_DAEMON_EXE", "SERIALWRAP_AB_LABEL", "SW_BASELINE_PYTHON",
    "SW_P7_SOCKET", "SW_BUNDLE",
)


def _clean_env(**extra: str) -> dict[str, str]:
    env = dict(os.environ)
    for key in _SCRUBBED_ENV:
        env.pop(key, None)
    env.update(extra)
    return env


def _write_context(path: Path, value: Any) -> bytes:
    """刻意用非正規化排版（縮排 3、CRLF），讓「SHA 為原位元組」不能靠重新序列化湊出來。"""
    raw = (json.dumps(value, ensure_ascii=False, indent=3) + "\r\n").encode("utf-8")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(raw)
    return raw


# ──────────────────────────────────────────────────────────────────────────
# 一、plugin 的 context 讀寫（前四列）
# ──────────────────────────────────────────────────────────────────────────

_CHILD_CONFTEST = '''\
import importlib.util
import sys


def pytest_configure(config):
    # 與 tests/contract_blackbox/conftest.py 相同：以路徑載入 plugin，再以具名 plugin 註冊；
    # 此處不把 repo 根加進 sys.path，plugin 必須自行補（設計 §1.2）。
    spec = importlib.util.spec_from_file_location("resource_report_plugin", {plugin!r})
    mod = importlib.util.module_from_spec(spec)
    sys.modules["resource_report_plugin"] = mod
    spec.loader.exec_module(mod)
    config.pluginmanager.register(mod, "sw_resource_report")
'''

_CHILD_TESTS = '''\
import json
import os
import pathlib
import sys

import pytest


def _mark(name):
    marker_dir = os.environ.get("SW_TEST_MARKER_DIR")
    if marker_dir:
        pathlib.Path(marker_dir, name).write_text("ran", encoding="utf-8")
        pathlib.Path(marker_dir, "probe.json").write_text(json.dumps({
            "path": [p for p in sys.path if p],
            "candidate_context_loaded": "tools.stage3.candidate_context" in sys.modules,
        }), encoding="utf-8")


def test_pass():
    _mark("pass")


def test_fail():
    _mark("fail")
    assert False, "fixture failure"


def test_skip():
    _mark("skip")
    pytest.skip("fixture skip")
'''


def _make_child(root: Path) -> Path:
    """暫存目錄內的最小 pytest 專案（含掛上 plugin 的 conftest）；回傳目錄。"""
    root.mkdir(parents=True, exist_ok=True)
    (root / "pytest.ini").write_text("[pytest]\n", encoding="utf-8")
    (root / "conftest.py").write_text(_CHILD_CONFTEST.format(plugin=str(PLUGIN_PATH)), encoding="utf-8")
    (root / "test_min.py").write_text(_CHILD_TESTS, encoding="utf-8")
    return root


def _run_child(child: Path, *, select: str | None, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    argv = [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "test_min.py"]
    if select:
        argv += ["-k", select]
    return subprocess.run(argv, cwd=str(child), env=env, capture_output=True, text=True, timeout=120, check=False)


def _load_report(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def test_resource_report_run_context_recorded(tmp_path: Path):
    """設 env 且 context 合法 → 報告記 ``stage3_context``（SHA 為檔案原位元組）；schema 明文規範並拒收壞值。"""
    child = _make_child(tmp_path / "child")
    context_path = tmp_path / "ctx" / "run-context.json"
    raw = _write_context(context_path, CONTEXT)
    report_path = tmp_path / "out" / "l1-results.json"
    marker_dir = tmp_path / "markers"
    marker_dir.mkdir()

    result = _run_child(child, select="test_pass", env=_clean_env(
        **{REPORT_ENV: str(report_path), CONTEXT_ENV: str(context_path), "SW_TEST_MARKER_DIR": str(marker_dir)}))
    assert result.returncode == 0, result.stdout + result.stderr
    report = _load_report(report_path)
    assert report["finished"] is True
    assert report.get("stage3_context") == {"sha256": hashlib.sha256(raw).hexdigest(), "context": CONTEXT}, \
        "報告缺少 stage3_context，或 sha256／context 不是檔案原位元組的 SHA256 與七個欄位"

    # schema：選填屬性，嚴格度比照 l15_manifest.schema.json（U8）。
    import jsonschema

    schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))
    l15 = json.loads(L15_SCHEMA_PATH.read_text(encoding="utf-8"))
    assert "stage3_context" in schema["properties"], "l1_results.schema.json 未宣告 stage3_context"
    assert "stage3_context" not in schema["required"], "stage3_context 必須是選填"
    assert schema["properties"]["stage3_context"] == l15["properties"]["stage3_context"]
    validator = jsonschema.Draft202012Validator(schema)
    validator.validate(report)
    for field, value in CONTEXT.items():
        altered = json.loads(json.dumps(report))
        altered["stage3_context"]["context"][field] = value + "\n"
        assert not validator.is_valid(altered), field
    altered = json.loads(json.dumps(report))
    altered["stage3_context"]["context"]["extra"] = "x"
    assert not validator.is_valid(altered), "context 多欄"
    altered = json.loads(json.dumps(report))
    altered["stage3_context"]["sha256"] += "\n"
    assert not validator.is_valid(altered), "stage3_context.sha256"


_BAD_CONTEXT_KINDS = [
    # (kind, 是否同時設 SW_RESOURCE_REPORT)
    ("missing-file", True),
    ("directory", True),
    ("invalid-json", True),
    ("non-utf8", True),
    ("extra-field", True),
    ("missing-field", True),
    ("empty-value", True),
    ("newline-value", True),
    # U7(1)：只設 context、不設 SW_RESOURCE_REPORT 也要驗。
    ("extra-field", False),
    ("missing-file", False),
]
# 例外文字（來自 candidate_context 與 OS）不得出現在輸出：訊息只放例外型別與受控 code（s3「待辦」第 1 條）。
_FORBIDDEN_FRAGMENTS = (
    "must contain exactly", "must match", "64-character", "32 lowercase", "linux or windows", "invalid format",
    "not valid UTF-8", "No such file", "Is a directory", "Expecting", "codec can't decode",
)


@pytest.mark.parametrize(("kind", "with_report"), _BAD_CONTEXT_KINDS,
                         ids=[f"{kind}{'' if with_report else '-no-report-env'}" for kind, with_report in _BAD_CONTEXT_KINDS])
def test_resource_report_invalid_run_context_exits_2(tmp_path: Path, kind: str, with_report: bool):
    """context 不可讀或不合法 → 退出碼 2；本體未執行、報告不存在（舊報告被刪除），輸出不含例外文字或路徑。"""
    child = _make_child(tmp_path / "child")
    context_path = tmp_path / "ctx-secret-dir" / "run-context.json"
    context_path.parent.mkdir()
    if kind == "directory":
        context_path.mkdir()
    elif kind == "invalid-json":
        context_path.write_bytes(b"{not json")
    elif kind == "non-utf8":
        context_path.write_bytes(b"\xff\xfe\x00")
    elif kind == "extra-field":
        _write_context(context_path, {**CONTEXT, "extra": "x"})
    elif kind == "missing-field":
        _write_context(context_path, {key: value for key, value in CONTEXT.items() if key != "run_id"})
    elif kind == "empty-value":
        _write_context(context_path, {**CONTEXT, "rc_tag": ""})
    elif kind == "newline-value":
        _write_context(context_path, {**CONTEXT, "run_id": CONTEXT["run_id"] + "\n"})
    else:
        assert kind == "missing-file"

    marker_dir = tmp_path / "markers"
    marker_dir.mkdir()
    extra = {CONTEXT_ENV: str(context_path), "SW_TEST_MARKER_DIR": str(marker_dir)}
    report_path = tmp_path / "out" / "l1-results.json"
    if with_report:
        report_path.parent.mkdir()
        report_path.write_text(json.dumps({"finished": True, "stale": True}), encoding="utf-8")
        extra[REPORT_ENV] = str(report_path)

    result = _run_child(child, select=None, env=_clean_env(**extra))
    output = result.stdout + result.stderr
    assert result.returncode == 2, f"預期退出碼 2，實際 {result.returncode}\n{output}"
    assert list(marker_dir.iterdir()) == [], "context 無效時不得執行任何案例本體"
    if with_report:
        assert not report_path.exists(), "無效 context 不得留下報告（含上一輪的舊報告）"
    assert "ctx-secret-dir" not in output, "輸出不得含 context 路徑"
    for fragment in _FORBIDDEN_FRAGMENTS:
        assert fragment not in output, f"輸出不得含例外文字：{fragment!r}"


def _normalized_outcome(report: dict[str, Any]) -> dict[str, Any]:
    return {key: value for key, value in report.items() if key != "stage3_context"}


@pytest.mark.parametrize("outcome", ["pass", "fail", "skip"])
def test_resource_report_without_run_context_is_unchanged(tmp_path: Path, outcome: str):
    """未設 env：報告不含 ``stage3_context``、不讀 context、不動 sys.path；設 env 的報告除該鍵外逐欄相同。"""
    child = _make_child(tmp_path / "child")
    select = f"test_{outcome}"

    plain_markers = tmp_path / "plain-markers"
    plain_markers.mkdir()
    plain_report = tmp_path / "plain" / "l1-results.json"
    plain = _run_child(child, select=select, env=_clean_env(
        **{REPORT_ENV: str(plain_report), "SW_TEST_MARKER_DIR": str(plain_markers)}))
    plain_data = _load_report(plain_report)
    assert "stage3_context" not in plain_data
    probe = json.loads((plain_markers / "probe.json").read_text(encoding="utf-8"))
    assert probe["candidate_context_loaded"] is False, "未設 env 不得 import candidate_context"
    on_path = {Path(entry).resolve() for entry in probe["path"]}
    assert REPO_ROOT.resolve() not in on_path, "未設 env 不得把 repo 根加進 sys.path"

    context_path = tmp_path / "ctx" / "run-context.json"
    raw = _write_context(context_path, CONTEXT)
    env_markers = tmp_path / "env-markers"
    env_markers.mkdir()
    env_report = tmp_path / "with-context" / "l1-results.json"
    with_context = _run_child(child, select=select, env=_clean_env(
        **{REPORT_ENV: str(env_report), CONTEXT_ENV: str(context_path), "SW_TEST_MARKER_DIR": str(env_markers)}))
    env_data = _load_report(env_report)

    # 沒有這個前提，下面的「逐欄相同」在功能不存在時會空洞地成立。
    assert env_data.get("stage3_context") == {"sha256": hashlib.sha256(raw).hexdigest(), "context": CONTEXT}
    assert with_context.returncode == plain.returncode
    assert _normalized_outcome(env_data) == _normalized_outcome(plain_data), "設 env 只能多出 stage3_context"
    assert plain_data["exit_code"] == plain.returncode
    assert [row["outcome"] for row in plain_data["results"]] == [{"pass": "passed", "fail": "failed", "skip": "skipped"}[outcome]]
    assert plain_data["collected"] == [f"test_min.py::test_{outcome}"]


@pytest.mark.parametrize("mode", ["root-and-blackbox-conftest", "blackbox-conftest-standalone"])
def test_resource_report_run_context_under_contract_blackbox_conftest(tmp_path: Path, mode: str):
    """以 ``tests/contract_blackbox -k <不命中>`` 執行：root conftest 的隔離不吃掉 env，黑箱 conftest 重用同一 plugin。"""
    context_path = tmp_path / "ctx" / "run-context.json"
    raw = _write_context(context_path, CONTEXT)
    report_path = tmp_path / "out" / "l1-results.json"
    argv = [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", f"--basetemp={tmp_path / 'basetemp'}"]
    if mode == "blackbox-conftest-standalone":
        argv.append("--confcutdir=tests/contract_blackbox")
    argv += ["tests/contract_blackbox", "-k", "no_such_case_zz_producers"]
    result = subprocess.run(
        argv, cwd=str(REPO_ROOT), capture_output=True, text=True, timeout=300, check=False,
        env=_clean_env(**{REPORT_ENV: str(report_path), CONTEXT_ENV: str(context_path)}),
    )
    assert result.returncode in (0, 5), f"pytest failed: {result.stdout}\n{result.stderr}"
    report = _load_report(report_path)
    assert report["finished"] is True
    assert report.get("stage3_context") == {"sha256": hashlib.sha256(raw).hexdigest(), "context": CONTEXT}


# ──────────────────────────────────────────────────────────────────────────
# 二、CLI 觀測產生端（後三列）
# ──────────────────────────────────────────────────────────────────────────

# 替身 CLI：以 ``SERIALWRAP_CLI_EXE=<stub.py>`` 走 ``[sys.executable, stub]``（可攜）。行為只由 argv 決定，
# 沒有時序依賴；「第幾次呼叫回什麼」由計數檔（呼叫次數）決定。
_STUB_SRC = '''\
import json
import os
import sys
import time

args = sys.argv[1:]
if len(args) >= 2 and args[0] == "--socket":
    args = args[2:]
state_dir = os.environ.get("SW_TEST_STUB_DIR")
key = " ".join(args[:2])
count = 0
if state_dir:
    counter = os.path.join(state_dir, "count-" + key.replace(" ", "_").replace("/", "_"))
    count = os.path.getsize(counter) if os.path.exists(counter) else 0
    with open(counter, "ab") as fp:
        fp.write(b"x")
script = {}
if os.environ.get("SW_TEST_STUB_SCRIPT"):
    with open(os.environ["SW_TEST_STUB_SCRIPT"], encoding="utf-8") as fp:
        script = json.load(fp)
if key in script:
    items = script[key]
    print(json.dumps(items[min(count, len(items) - 1)]))
    sys.exit(0)
verb = args[0] if args else ""
if verb == "fail":
    sys.stderr.write("boom\\n")
    sys.exit(3)
if verb == "noisy":
    sys.stdout.buffer.write(b"out-line\\n")
    sys.stdout.buffer.flush()
    sys.stderr.buffer.write(b"err-line\\n")
    sys.stderr.buffer.flush()
    sys.exit(0)
if verb == "bytes":
    sys.stdout.buffer.write(b"\\xff\\xfe-bytes\\n")
    sys.exit(0)
if verb == "sleep":
    time.sleep(float(args[1]))
    print(json.dumps({"ok": True, "slept": args[1]}))
    sys.exit(0)
if verb == "hold":
    # started-<id> 寫入自己的 pid（先寫暫存檔再改名，讓「檔案存在」時內容必然完整）；
    # 離開前寫 exited-<id>，供測試以明確事件確認替身已放行並結束（design-newwork §7.4 執行細節第 5 點）。
    started = os.path.join(state_dir, "started-" + args[1])
    with open(started + ".tmp", "w") as fp:
        fp.write(str(os.getpid()))
    os.replace(started + ".tmp", started)
    gate = os.path.join(state_dir, "gate-" + args[1])
    deadline = time.monotonic() + 120      # 最後防線；正常由測試寫 gate 放行
    while not os.path.exists(gate) and time.monotonic() < deadline:
        time.sleep(0.01)
    with open(os.path.join(state_dir, "exited-" + args[1]), "w") as fp:
        fp.write("exited")
    try:                                    # driver 可能已結束（stdout pipe 已無讀端）
        print(json.dumps({"ok": True, "held": args[1]}))
        sys.stdout.flush()
    except OSError:
        pass
    sys.exit(0)
print(json.dumps({"ok": True, "argv": args}))
'''

_DRIVER_SRC = '''\
import inspect
import json
import os
import subprocess
import sys
import threading
import time
from pathlib import Path
import atexit

# 「晚到完成事件」情境要在寫入端的 flush 之後才執行：atexit 為後進先出，所以本掛鉤必須在 import
# bb_harness 之前註冊（寫入端無論在 import 或第一次取號時註冊，都會晚於本掛鉤，因此先執行）。
_AFTER_FLUSH = []


def _run_after_flush():
    for hook in _AFTER_FLUSH:
        hook()


atexit.register(_run_after_flush)

ROOT = Path(os.environ["SW_TEST_REPO"])
sys.path[:0] = [str(ROOT / "tests"), str(ROOT / "tests" / "contract_blackbox")]
import bb_harness  # noqa: E402

ENV = dict(os.environ)
STUB2 = os.environ["SW_TEST_STUB2"]
STATE = Path(os.environ["SW_TEST_STUB_DIR"])
RESULT = {
    "prefix": bb_harness.cli_prefix(),
    "has_observe": "observe" in inspect.signature(bb_harness.run_cli).parameters,
}


def _text(data):
    return data.decode("utf-8", errors="replace")


def _count(key):
    path = STATE / ("count-" + key.replace(" ", "_"))
    return path.stat().st_size if path.exists() else 0


def _daemon():
    from slice21 import harness as sh

    class Alive:
        def poll(self):
            return None

    root = Path(os.environ["SW_TEST_WORKDIR"])
    return sh.Slice21Daemon(root=root, env=ENV, endpoint=str(root / "d.sock"), state_dir=root / "state",
                            wal_dir=root / "wal", targets={}, proc=Alive(), cli="stub")


def records():
    calls = [(["session", "list"], {}), (["cmd", "submit", "--cmd", "echo hi"], {}), (["fail", "x"], {}),
             (["noisy", "y"], {"merge_stderr": True}), (["noisy", "y"], {}), (["bytes", "z"], {})]
    rows = []
    for args, kwargs in calls:
        r = bb_harness.run_cli(args, env=ENV, **kwargs)
        rows.append({"args": args, "merge_stderr": bool(kwargs), "rc": r.rc, "stdout": r.stdout.hex(),
                     "stderr": r.stderr.hex()})
    RESULT["calls"] = rows


def slice21_sw():
    d = _daemon()
    d.sw("session", "list")                       # cli_cmd 為空：走 run_cli，只能記一次
    d.cli_cmd = [sys.executable, STUB2]           # 與 cli_prefix() 不同：繞過 run_cli
    RESULT["bypass"] = d.sw("session", "list")


def bb_l15_run_cli():
    import bb_l15

    r = bb_l15.run_cli(Path(sys.executable), [STUB2, "bl15", "x"], ENV)
    RESULT["bl15"] = {"rc": r.returncode, "stdout": r.stdout}


def shared_sequence():
    import bb_l15

    bb_harness.run_cli(["first", "a"], env=ENV)
    d = _daemon()
    d.cli_cmd = [sys.executable, STUB2]
    d.sw("second", "b")
    bb_l15.run_cli(Path(sys.executable), [STUB2, "third", "c"], ENV)
    bb_harness.run_cli(["fourth", "d"], env=ENV)


def polling_bb_p7():
    import bb_p7

    bb_p7.wait_state(ENV, "COM0", "READY", timeout_s=60.0)         # 3 次輪詢（ATTACHED、ATTACHED、READY）
    if RESULT["has_observe"]:
        bb_harness.run_cli(["session", "list"], env=ENV, observe=False)   # 明確排除
    bb_harness.run_cli(["session", "list"], env=ENV)               # 與輪詢同形、無明確參數：必須記錄
    bb_harness.run_cli(["fail", "after"], env=ENV)
    RESULT["session_list_calls"] = _count("session list")


def polling_slice21():
    d = _daemon()
    d.wait_state("COM0", "READY", timeout=60.0)                    # 3 次輪詢（預設路徑）
    d.wait_command_done("c-1", timeout=60.0)                       # 2 次輪詢
    d.cli_cmd = [sys.executable, STUB2]
    d.wait_state("COM0", "READY", timeout=60.0)                    # 2 次輪詢（繞過 run_cli 的路徑）
    d.sw("cmd", "submit", "--cmd", "x")                            # 繞過路徑的一般呼叫：記錄
    d.cli_cmd = []
    d.sw("session", "list")                                        # 與輪詢同形、無明確參數：記錄
    RESULT["session_list_calls"] = _count("session list")
    RESULT["cmd_status_calls"] = _count("cmd status")


def many_threads():
    errors = []

    def worker(tid):
        try:
            for i in range(6):
                bb_harness.run_cli(["ping", f"t{tid}-{i}"], env=ENV)
        except BaseException as exc:  # noqa: BLE001
            errors.append(repr(exc))

    threads = [threading.Thread(target=worker, args=(tid,)) for tid in range(8)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert not errors, errors


def start_order():
    started = STATE / "started-A"
    holder = threading.Thread(target=lambda: bb_harness.run_cli(["hold", "A"], env=ENV))
    holder.start()
    try:
        deadline = time.monotonic() + 60
        while not started.exists():          # 等替身發出「A 已開始」的明確事件
            assert time.monotonic() < deadline, "A 未開始"
            time.sleep(0.005)
        bb_harness.run_cli(["ping", "B"], env=ENV)     # B 在 A 之後開始，卻先完成
    finally:
        (STATE / "gate-A").write_text("go", encoding="utf-8")
        holder.join()


def timeout_row():
    bb_harness.run_cli(["ping", "a"], env=ENV)
    try:
        bb_harness.run_cli(["sleep", "30"], env=ENV, timeout_s=1.0)
    except subprocess.TimeoutExpired as exc:
        RESULT["raised"] = type(exc).__name__
        RESULT["timeout_attr"] = exc.timeout
    bb_harness.run_cli(["ping", "c"], env=ENV)


def error_row():
    # 啟動前的 SERIALWRAP_CLI_EXE 指向不存在的路徑（由測試於 driver 啟動時設定）。
    try:
        bb_harness.run_cli(["ping", "x"], env=ENV)
    except FileNotFoundError as exc:
        RESULT["raised"] = type(exc).__name__
        RESULT["message"] = str(exc)
    import bb_l15

    bb_l15.run_cli(Path(sys.executable), [STUB2, "after", "y"], ENV)


def _hold_a_then_ping_b():
    """A 取號後被替身卡住（daemon 執行緒）；B 在 A 之後開始、先完成；主程式不 join 直接結束。"""
    done = threading.Event()
    held = {}

    def hold_a():
        try:
            held["rc"] = bb_harness.run_cli(["hold", "A"], env=ENV).rc
        finally:
            done.set()

    threading.Thread(target=hold_a, daemon=True).start()
    started = STATE / "started-A"
    deadline = time.monotonic() + 60
    while not started.exists():              # 等替身發出「A 已開始」的明確事件
        assert time.monotonic() < deadline, "A 未開始"
        time.sleep(0.005)
    bb_harness.run_cli(["ping", "B"], env=ENV)
    log = Path(os.environ["SW_STAGE3_CLI_LOG"])
    snapshot = {"exists": log.exists(), "size": log.stat().st_size if log.exists() else 0}
    (STATE / "pre-exit.json").write_text(json.dumps(snapshot), encoding="utf-8")
    return done, held


def incomplete_at_exit():
    _hold_a_then_ping_b()          # 回傳後行程結束，A 仍未完成


def late_completion_after_flush():
    done, held = _hold_a_then_ping_b()

    def after_flush():
        (STATE / "gate-A").write_text("go", encoding="utf-8")     # 放行 A：它的完成事件晚於寫入端的 flush
        a_returned = done.wait(60)
        c = bb_harness.run_cli(["ping", "C"], env=ENV)             # flush 之後的新呼叫：不配號、不記錄
        (STATE / "post-flush.json").write_text(json.dumps(
            {"a_returned": a_returned, "a_rc": held.get("rc"), "c_rc": c.rc}), encoding="utf-8")

    _AFTER_FLUSH.append(after_flush)


def observe_helpers():
    import bb_l15
    import bb_p7
    from slice21 import harness as sh

    helpers = {"bb_harness.run_cli": bb_harness.run_cli, "Slice21Daemon.sw": sh.Slice21Daemon.sw,
               "bb_p7.cli_json": bb_p7.cli_json, "bb_l15.run_cli": bb_l15.run_cli}
    signatures = {}
    for name, fn in helpers.items():
        param = inspect.signature(fn).parameters.get("observe")
        signatures[name] = None if param is None else {"kind": param.kind.name, "default": repr(param.default)}
    RESULT["signatures"] = signatures

    seen = {"bb_p7.wait_state": [], "Slice21Daemon.wait_state": [], "Slice21Daemon.wait_command_done": []}

    def recorder(bucket):
        def run(args, **kwargs):
            bucket.append(kwargs.get("observe", "UNSET"))
            if "cmd" in list(args):
                body = {"command": {"done_at": 1}}
            else:
                body = {"sessions": [{"com": "COM0", "state": "READY"}]}
            return bb_harness.CliResult(rc=0, stdout=json.dumps(body).encode("utf-8"), stderr=b"")
        return run

    bb_p7.run_cli = recorder(seen["bb_p7.wait_state"])
    bb_p7.wait_state(ENV, "COM0", "READY", timeout_s=5.0)
    sh.run_cli = recorder(seen["Slice21Daemon.wait_state"])
    _daemon().wait_state("COM0", "READY", timeout=5.0)
    sh.run_cli = recorder(seen["Slice21Daemon.wait_command_done"])
    _daemon().wait_command_done("c-1", timeout=5.0)
    RESULT["polling_observe"] = seen


SCENARIOS = {f.__name__: f for f in (records, slice21_sw, bb_l15_run_cli, shared_sequence, polling_bb_p7,
                                     polling_slice21, many_threads, start_order, timeout_row, error_row,
                                     incomplete_at_exit, late_completion_after_flush, observe_helpers)}

if __name__ == "__main__":
    SCENARIOS[sys.argv[1]]()
    print(json.dumps(RESULT))
'''

_POLL_SCRIPT = {
    "session list": [
        {"sessions": [{"com": "COM0", "state": "ATTACHED"}]},
        {"sessions": [{"com": "COM0", "state": "ATTACHED"}]},
        {"sessions": [{"com": "COM0", "state": "READY"}]},
        {"sessions": [{"com": "COM0", "state": "ATTACHED"}]},
        {"sessions": [{"com": "COM0", "state": "READY"}]},
    ],
    "cmd status": [{"command": {}}, {"command": {"done_at": 1}}],
}


class _Run:
    def __init__(self, result: dict[str, Any], log: Path, logdir: Path, workdir: Path, stub2: Path, stdout: str):
        self.result = result
        self.log = log
        self.logdir = logdir
        self.workdir = workdir
        self.stub2 = stub2
        self.stdout = stdout


class _Prepared:
    def __init__(self, env: dict[str, str], driver: Path, stub: Path, stub2: Path, state: Path, logdir: Path,
                 workdir: Path, log_path: Path):
        self.env = env
        self.driver = driver
        self.stub = stub
        self.stub2 = stub2
        self.state = state
        self.logdir = logdir
        self.workdir = workdir
        self.log_path = log_path


def _prepare_driver(root: Path, *, log: bool, script: dict[str, Any] | None = None,
                    env_overrides: dict[str, str] | None = None) -> _Prepared:
    bin_dir = root / "bin"
    bin_dir.mkdir(parents=True)
    stub = bin_dir / "stub-cli.py"
    stub2 = bin_dir / "stub-cli-other.py"
    driver = bin_dir / "driver.py"
    stub.write_text(_STUB_SRC, encoding="utf-8")
    stub2.write_text(_STUB_SRC, encoding="utf-8")
    driver.write_text(_DRIVER_SRC, encoding="utf-8")
    state = root / "stub-state"
    logdir = root / "logdir"
    workdir = root / "work"
    for directory in (state, logdir, workdir):
        directory.mkdir()
    env = _clean_env(
        SERIALWRAP_CLI_EXE=str(stub), SW_TEST_REPO=str(REPO_ROOT), SW_TEST_STUB2=str(stub2),
        SW_TEST_STUB_DIR=str(state), SW_TEST_WORKDIR=str(workdir),
    )
    if script is not None:
        script_path = root / "script.json"
        script_path.write_text(json.dumps(script), encoding="utf-8")
        env["SW_TEST_STUB_SCRIPT"] = str(script_path)
    log_path = logdir / "cli-observations.ndjson"
    if log:
        env[CLI_LOG_ENV] = str(log_path)
    env.update(env_overrides or {})
    return _Prepared(env, driver, stub, stub2, state, logdir, workdir, log_path)


def _run_driver(root: Path, scenario: str, *, log: bool, script: dict[str, Any] | None = None,
                env_overrides: dict[str, str] | None = None) -> _Run:
    prep = _prepare_driver(root, log=log, script=script, env_overrides=env_overrides)
    result = subprocess.run([sys.executable, str(prep.driver), scenario], cwd=str(prep.workdir), env=prep.env,
                            capture_output=True, text=True, timeout=300, check=False)
    assert result.returncode == 0, f"driver {scenario} 失敗：\n{result.stdout}\n{result.stderr}"
    return _Run(json.loads(result.stdout.splitlines()[-1]), prep.log_path, prep.logdir, prep.workdir, prep.stub2,
                result.stdout)


def _rows(log: Path) -> list[dict[str, Any]]:
    """讀 cli-observations.ndjson，並核對 stage3-cli-observations.v1 的逐行格式。"""
    assert log.is_file(), f"設了 {CLI_LOG_ENV} 卻沒有產生 CLI 觀測檔"
    raw = log.read_bytes()
    assert raw.endswith(b"\n"), "檔尾必須是 LF"
    lines = raw.decode("utf-8").split("\n")[:-1]
    rows = []
    for index, line in enumerate(lines):
        row = json.loads(line)
        assert isinstance(row, dict) and set(row) == {"call_index", "argv", "rc", "stdout"}, line
        assert list(row) == sorted(row), "以 sort_keys 寫出（設計 §4.4）"
        assert row["call_index"] == index and not isinstance(row["call_index"], bool), \
            f"call_index 必須等於行號減 1：第 {index + 1} 行為 {row['call_index']!r}"
        assert isinstance(row["argv"], list) and row["argv"] and all(isinstance(t, str) for t in row["argv"])
        assert isinstance(row["rc"], int) and not isinstance(row["rc"], bool)
        assert isinstance(row["stdout"], str)
        rows.append(row)
    return rows


def test_cli_observation_capture_records_each_call(tmp_path: Path):
    """設 env 後每次 ``run_cli`` 一行；未設 env 不建檔且回傳值與設 env 時相同。"""
    plain = _run_driver(tmp_path / "plain", "records", log=False)
    assert list(plain.logdir.iterdir()) == [] and list(plain.workdir.iterdir()) == [], "未設 env 不得建任何檔"
    observed = _run_driver(tmp_path / "observed", "records", log=True)
    assert observed.result["calls"] == plain.result["calls"], "設 env 不得改變 run_cli 的回傳值"

    rows = _rows(observed.log)
    calls = observed.result["calls"]
    assert len(rows) == len(calls) == 6
    prefix = observed.result["prefix"]
    for row, call in zip(rows, calls):
        assert row["argv"] == [*prefix, *call["args"]]
        assert row["rc"] == call["rc"]
    assert [row["rc"] for row in rows] == [0, 0, 3, 0, 0, 0]
    # stdout 原樣記錄：merge_stderr 的呼叫含 stderr，否則不含；非 UTF-8 的輸出仍是字串且整檔可解碼。
    for index in (0, 1, 2):
        assert rows[index]["stdout"] == bytes.fromhex(calls[index]["stdout"]).decode("utf-8")
    assert rows[3]["stdout"] == "out-line\nerr-line\n"
    assert rows[4]["stdout"] == "out-line\n"
    assert isinstance(rows[5]["stdout"], str) and rows[5]["stdout"].endswith("-bytes\n")


@pytest.mark.parametrize("scenario", [
    "slice21-sw-bypass", "bb-l15-run-cli", "shared-sequence-across-paths",
    "polling-bb-p7-wait-state", "polling-slice21-waits",
])
def test_cli_observation_capture_covers_bypass_paths(tmp_path: Path, scenario: str):
    """繞過 ``bb_harness.run_cli`` 的呼叫路徑也要寫（slice21 ``Slice21Daemon.sw`` 的 ``cli_cmd`` 分支、
    ``bb_l15.run_cli``——它自己呼叫 ``subprocess.run``，同屬繞道，設計 §7.2(5)）；輪詢只依 helper 的明確
    ``observe=False`` 排除，不依呼叫內容（例如 argv 是否為 ``session list``）猜測（§7.2(1)）。"""
    if scenario == "slice21-sw-bypass":
        run = _run_driver(tmp_path, "slice21_sw", log=True)
        rows = _rows(run.log)
        assert len(rows) == 2, f"預設路徑記一次、繞過路徑記一次，實際 {len(rows)} 行"
        endpoint = str(run.workdir / "d.sock")
        assert rows[0]["argv"] == [*run.result["prefix"], "--socket", endpoint, "session", "list"]
        assert rows[1]["argv"] == [sys.executable, str(run.stub2), "--socket", endpoint, "session", "list"]
        assert rows[1]["rc"] == 0
        assert json.loads(rows[1]["stdout"]) == {"ok": True, "argv": ["session", "list"]}
        assert run.result["bypass"]["_rc"] == 0
    elif scenario == "bb-l15-run-cli":
        # bb_l15.run_cli 不經 bb_harness.run_cli，自行呼叫 subprocess.run：同樣必須寫一行。
        run = _run_driver(tmp_path, "bb_l15_run_cli", log=True)
        rows = _rows(run.log)
        assert len(rows) == 1
        assert rows[0]["argv"] == [sys.executable, str(run.stub2), "bl15", "x"]
        assert rows[0]["rc"] == run.result["bl15"]["rc"] == 0
        assert rows[0]["stdout"] == run.result["bl15"]["stdout"]
    elif scenario == "shared-sequence-across-paths":
        run = _run_driver(tmp_path, "shared_sequence", log=True)
        rows = _rows(run.log)        # call_index 連號由 _rows 核對：三條路徑共用同一個編號
        assert [row["argv"][-2:] for row in rows] == [["first", "a"], ["second", "b"], ["third", "c"], ["fourth", "d"]]
    elif scenario == "polling-bb-p7-wait-state":
        run = _run_driver(tmp_path, "polling_bb_p7", log=True, script=_POLL_SCRIPT)
        assert run.result["has_observe"], "bb_harness.run_cli 沒有明確的 observe 參數（輪詢排除只能由明確參數決定）"
        assert run.result["session_list_calls"] == 5, "輪詢 3 次＋明確排除 1 次＋直接 1 次都必須真的呼叫 CLI"
        rows = _rows(run.log)
        assert [row["argv"][len(run.result["prefix"]):] for row in rows] == [["session", "list"], ["fail", "after"]], \
            "輪詢與 observe=False 的呼叫不得記錄、也不得佔用 call_index；與輪詢同形但無明確參數的呼叫必須記錄"
    else:
        # 預設分支與繞過分支（cli_cmd）上的輪詢，都只靠 observe=False 排除；同形的直接呼叫不排除。
        assert scenario == "polling-slice21-waits"
        run = _run_driver(tmp_path, "polling_slice21", log=True, script=_POLL_SCRIPT)
        assert run.result["session_list_calls"] == 6 and run.result["cmd_status_calls"] == 2
        rows = _rows(run.log)
        assert [row["argv"][-2:] for row in rows] == [["--cmd", "x"], ["session", "list"]], \
            "預設與繞過兩條路徑上的輪詢都不得記錄；一般呼叫與同形直接呼叫必須記錄"


@pytest.mark.parametrize("scenario", ["concurrent-threads", "start-order"])
def test_cli_observation_capture_is_append_safe(tmp_path: Path, scenario: str):
    """多執行緒同時呼叫：每行都是完整 JSON、``call_index`` 不重複不跳號，且依「開始順序」編號。"""
    if scenario == "concurrent-threads":
        run = _run_driver(tmp_path, "many_threads", log=True)
        rows = _rows(run.log)    # 每行完整 JSON、call_index == 行號減 1
        assert len(rows) == 48
        assert sorted(row["argv"][-1] for row in rows) == sorted(f"t{t}-{i}" for t in range(8) for i in range(6))
        assert all(row["argv"][-2] == "ping" and row["rc"] == 0 for row in rows)
    else:
        run = _run_driver(tmp_path, "start_order", log=True)
        rows = _rows(run.log)
        assert [row["argv"][-2:] for row in rows] == [["hold", "A"], ["ping", "B"]], \
            "先開始的 A（後完成）必須是 call_index 0；call_index 依開始順序，不是完成順序"


# ──────────────────────────────────────────────────────────────────────────
# 三、第三批：逾時／錯誤／incomplete 列、flush 後丟棄、已存在即拒絕、零呼叫、變體串接、observe 參數
# ──────────────────────────────────────────────────────────────────────────

_NORMAL_KEYS = {"call_index", "argv", "rc", "stdout"}


def _all_rows(log: Path) -> list[dict[str, Any]]:
    """讀 cli-observations.ndjson，容許 timeout／error／incomplete 列（``_rows`` 只收正常完成的四鍵列）。

    每列逐位元組須等於 ``sort_keys``＋緊湊分隔符的序列化（設計 §7.2(3)：與其他列相同），``call_index`` 等於行號減 1。
    """
    assert log.is_file(), f"設了 {CLI_LOG_ENV} 卻沒有產生 CLI 觀測檔"
    raw = log.read_bytes()
    assert raw == b"" or raw.endswith(b"\n"), "檔尾必須是 LF"
    rows = []
    for index, line in enumerate(raw.decode("utf-8").split("\n")[:-1]):
        row = json.loads(line)
        assert line == json.dumps(row, sort_keys=True, separators=(",", ":"), ensure_ascii=False), line
        assert row["call_index"] == index and not isinstance(row["call_index"], bool), \
            f"call_index 必須等於行號減 1：第 {index + 1} 行為 {row['call_index']!r}"
        assert isinstance(row["argv"], list) and row["argv"] and all(isinstance(t, str) for t in row["argv"])
        keys = set(row)
        if keys == _NORMAL_KEYS:
            assert isinstance(row["rc"], int) and not isinstance(row["rc"], bool) and isinstance(row["stdout"], str)
        elif keys == _NORMAL_KEYS | {"timeout"}:
            assert row["timeout"] is True and row["rc"] is None and row["stdout"] is None, line
        elif keys == _NORMAL_KEYS | {"error"}:
            assert isinstance(row["error"], str) and row["rc"] is None and row["stdout"] is None, line
        else:
            raise AssertionError(f"未預期的列鍵集合 {sorted(keys)}：{line}")
        rows.append(row)
    return rows


def _argv_tail(row: dict[str, Any], count: int = 2) -> list[str]:
    return row["argv"][-count:]


def test_cli_observation_timeout_row_written(tmp_path: Path):
    """替身 CLI 睡過 ``timeout_s``：照舊拋 ``TimeoutExpired``；該列恰為逾時列（不寫部分 stdout）；之後接續編號。"""
    run = _run_driver(tmp_path, "timeout_row", log=True)
    assert run.result.get("raised") == "TimeoutExpired", "逾時必須原樣重新拋出（測試行為不變）"
    assert run.result.get("timeout_attr") == 1.0
    rows = _all_rows(run.log)
    assert [row["call_index"] for row in rows] == [0, 1, 2]
    prefix = run.result["prefix"]
    assert rows[1] == {"argv": [*prefix, "sleep", "30"], "call_index": 1, "rc": None, "stdout": None, "timeout": True}
    assert [_argv_tail(rows[0]), _argv_tail(rows[2])] == [["ping", "a"], ["ping", "c"]]
    assert rows[0]["rc"] == rows[2]["rc"] == 0, "逾時列前後的呼叫仍是正常完成列"


def test_cli_observation_error_row_written(tmp_path: Path):
    """CLI 路徑不存在：照舊拋 ``FileNotFoundError``；該列為 ``error:"FileNotFoundError"``，不含訊息與路徑。"""
    missing = tmp_path / "no-such-dir-zz" / "serialwrap-cli"
    run = _run_driver(tmp_path / "run", "error_row", log=True, env_overrides={"SERIALWRAP_CLI_EXE": str(missing)})
    assert run.result.get("raised") == "FileNotFoundError", "啟動例外必須原樣重新拋出"
    message = run.result["message"]
    assert message, "前提：例外本身帶有訊息，才能證明列裡沒有它"
    rows = _all_rows(run.log)
    assert [row["call_index"] for row in rows] == [0, 1]
    assert rows[0]["argv"] == [str(missing), "ping", "x"]
    assert {key: value for key, value in rows[0].items() if key != "argv"} == {
        "call_index": 0, "error": "FileNotFoundError", "rc": None, "stdout": None}
    # argv[0] 本來就是 CLI 路徑；除 argv 外的欄位不得含例外訊息或路徑字串，整行也不得含例外訊息。
    line = (run.log.read_bytes().decode("utf-8").split("\n"))[0]
    assert message not in line and "No such file" not in line
    assert str(missing) not in json.dumps({key: value for key, value in rows[0].items() if key != "argv"})
    assert rows[1]["rc"] == 0 and _argv_tail(rows[1], 2) == ["after", "y"], "錯誤列之後的呼叫（bb_l15.run_cli 路徑）接續編號"


@contextlib.contextmanager
def _held_driver(root: Path, scenario: str) -> Iterator[_Prepared]:
    """以 ``Popen`` 啟動 driver（輸出導到檔案，不用 pipe），等它結束；``finally`` 放行替身並確認不留孤兒行程。

    替身 CLI 在 driver 結束後仍存活；若它繼承測試持有的 pipe，讀到 EOF 前會一直等，所以輸出一律導到檔案
    （design-newwork §7.4 執行細節 1）。等的是「行程結束」這個明確事件（§7.4 執行細節 3）。
    """
    prep = _prepare_driver(root, log=True)
    out_path, err_path = root / "driver.out", root / "driver.err"
    with out_path.open("wb") as out, err_path.open("wb") as err:
        proc = subprocess.Popen([sys.executable, str(prep.driver), scenario], cwd=str(prep.workdir), env=prep.env,
                                stdin=subprocess.DEVNULL, stdout=out, stderr=err)
    try:
        try:
            returncode = proc.wait(timeout=60)
        except subprocess.TimeoutExpired:
            pytest.fail("driver 在 60 秒內沒有結束")
        assert returncode == 0, f"driver {scenario} 失敗：\n{out_path.read_text(errors='replace')}\n" \
                                f"{err_path.read_text(errors='replace')}"
        yield prep
    finally:
        _release_and_reap(proc, prep)


def _stub_pids(stub: Path) -> list[int]:
    """掃 ``/proc/*/cmdline`` 找以該替身腳本為 argv 的行程（不用 pgrep -f／pkill -f）；無 /proc 的平台回空。"""
    proc_root = Path("/proc")
    if not proc_root.is_dir():
        return []
    needle = str(stub).encode("utf-8")
    pids = []
    for entry in proc_root.iterdir():
        if not entry.name.isdigit():
            continue
        try:
            argv = (entry / "cmdline").read_bytes().split(b"\0")
        except OSError:
            continue
        if needle in argv:
            pids.append(int(entry.name))
    return pids


def _kill(pid: int) -> None:
    with contextlib.suppress(OSError):
        os.kill(pid, getattr(signal, "SIGKILL", signal.SIGTERM))


def _release_and_reap(proc: subprocess.Popen[bytes], prep: _Prepared) -> None:
    """放行替身（寫 gate-A）、等它寫出 exited-A（上限 10 秒）；逾時依 started-A 的 pid 送 SIGKILL 並讓測試失敗。"""
    problems: list[str] = []
    if proc.poll() is None:
        proc.kill()
        proc.wait()
        problems.append("driver 沒有結束，已強制中止")
    (prep.state / "gate-A").write_text("go", encoding="utf-8")
    exited = prep.state / "exited-A"
    deadline = time.monotonic() + 10
    while not exited.exists() and time.monotonic() < deadline:
        time.sleep(0.02)
    started = prep.state / "started-A"
    pid = int(started.read_text(encoding="utf-8")) if started.exists() else None
    if started.exists() and not exited.exists():
        problems.append("替身沒有在 10 秒內寫出 exited-A")
        _kill(pid)
    # exited-A 先於替身真正結束：以 /proc 掃描確認該替身腳本已無行程（無 /proc 的平台略過）。
    deadline = time.monotonic() + 10
    while _stub_pids(prep.stub) and time.monotonic() < deadline:
        time.sleep(0.02)
    leftovers = _stub_pids(prep.stub)
    for leftover in leftovers:
        _kill(leftover)
    if leftovers:
        problems.append(f"殘留替身行程已強制結束：{leftovers}")
    if problems:
        pytest.fail("；".join(problems))


def test_cli_observation_incomplete_flushed_at_exit(tmp_path: Path):
    """行程結束時仍未完成的呼叫：寫 ``incomplete`` 列並 flush pending；退出處理在「取號時」就已註冊。

    driver：daemon 執行緒呼叫 ``hold A``（被替身卡住）→ 等 ``started-A`` → 主執行緒 ``ping B`` 完成 →
    寫 ``pre-exit.json`` 快照 → 不 join 直接結束。依延後寫出規則，B 的列在 A 完成前都暫留記憶體，所以快照時
    觀測檔不存在或為 0 位元組；若退出處理要等到第一次寫出才註冊，結束時 pending 的列會全部遺失。
    """
    with _held_driver(tmp_path, "incomplete_at_exit") as held:
        snapshot = json.loads((held.state / "pre-exit.json").read_text(encoding="utf-8"))
        assert snapshot["exists"] is False or snapshot["size"] == 0, \
            f"driver 結束前（A 未完成）觀測檔不得已有內容：{snapshot}"
        rows = _all_rows(held.log_path)
        assert len(rows) == 2, rows
        prefix = json.loads(_driver_prefix(held))
        assert rows[0] == {"argv": [*prefix, "hold", "A"], "call_index": 0, "error": "incomplete", "rc": None,
                           "stdout": None}
        assert set(rows[1]) == _NORMAL_KEYS and rows[1]["call_index"] == 1 and rows[1]["rc"] == 0
        assert _argv_tail(rows[1]) == ["ping", "B"]


def _driver_prefix(held: _Prepared) -> str:
    """driver 的 ``cli_prefix()``：替身是 ``.py``，故為 ``[sys.executable, <stub>]``。"""
    return json.dumps([sys.executable, str(held.stub)])


def test_cli_observation_late_completion_after_flush_dropped(tmp_path: Path):
    """flush 之後才完成的呼叫：不寫第二列、不改寫既有列；flush 之後的新呼叫不配號、不記錄。

    driver 在寫入端的 flush 之後（atexit 後進先出，掛鉤於 import 前註冊）才放行 A，等 A 的完成事件送達，
    再呼叫 ``ping C``；兩者的回傳值都不受影響，觀測檔仍只有 flush 時寫下的兩列。
    """
    with _held_driver(tmp_path, "late_completion_after_flush") as held:
        post = json.loads((held.state / "post-flush.json").read_text(encoding="utf-8"))
        assert post == {"a_returned": True, "a_rc": 0, "c_rc": 0}, \
            f"前提：A 必須在 flush 之後真的完成，且 flush 之後的呼叫回傳值不變：{post}"
        rows = _all_rows(held.log_path)
        assert len(rows) == 2, f"晚到的完成事件與關閉後的新呼叫都不得新增列：{rows}"
        assert [row["call_index"] for row in rows] == [0, 1], "不得有重複的 call_index"
        assert rows[0] == {"argv": [*json.loads(_driver_prefix(held)), "hold", "A"], "call_index": 0,
                           "error": "incomplete", "rc": None, "stdout": None}, "第 0 列必須維持 incomplete"
        assert _argv_tail(rows[1]) == ["ping", "B"] and rows[1]["rc"] == 0


def test_cli_observation_existing_log_exits_2(tmp_path: Path):
    """子程序 pytest 前先放一份舊檔 → 結束碼 2；測試本體沒有執行；舊檔位元組不變（重來，不接續）。"""
    stale = b"stale-evidence-must-not-be-touched\n"
    for with_report in (True, False):
        root = tmp_path / ("with-report" if with_report else "no-report-env")
        child = _make_child(root / "child")
        log = root / "logdir" / "cli-observations.ndjson"
        log.parent.mkdir()
        log.write_bytes(stale)
        markers = root / "markers"
        markers.mkdir()
        extra = {CLI_LOG_ENV: str(log), "SW_TEST_MARKER_DIR": str(markers)}
        if with_report:
            extra[REPORT_ENV] = str(root / "out" / "l1-results.json")
        result = _run_child(child, select="test_pass", env=_clean_env(**extra))
        output = result.stdout + result.stderr
        assert result.returncode == 2, f"預期退出碼 2（with_report={with_report}），實際 {result.returncode}\n{output}"
        assert list(markers.iterdir()) == [], "紀錄檔已存在時不得執行任何案例本體"
        assert log.read_bytes() == stale, "舊檔位元組必須不變（不接續、不截斷、不改寫）"


def test_cli_observation_empty_file_when_no_calls(tmp_path: Path):
    """設 env、零呼叫的子程序 pytest：結束時建立 0 位元組的觀測檔（零 CLI 案仍有檔可列入 source_files）。"""
    child = _make_child(tmp_path / "child")
    log = tmp_path / "logdir" / "cli-observations.ndjson"
    log.parent.mkdir()
    result = _run_child(child, select="test_pass", env=_clean_env(
        **{CLI_LOG_ENV: str(log), REPORT_ENV: str(tmp_path / "out" / "l1-results.json")}))
    assert result.returncode == 0, result.stdout + result.stderr
    assert log.is_file(), "零呼叫時 pytest_sessionfinish 必須建立觀測檔"
    assert log.read_bytes() == b""


_CHILD_PARAM_TESTS = '''\
import os
import sys
from pathlib import Path

import pytest

ROOT = Path(os.environ["SW_TEST_REPO"])
sys.path[:0] = [str(ROOT / "tests"), str(ROOT / "tests" / "contract_blackbox")]
import bb_harness  # noqa: E402


@pytest.mark.parametrize("variant", ["shell", "bcm", "prpl"])
def test_variants(variant):
    for index in range(2):
        result = bb_harness.run_cli(["ping", f"{variant}-{index}"], env=dict(os.environ))
        assert result.rc == 0
'''


def test_cli_observation_parametrized_variants_concatenate(tmp_path: Path):
    """基底 nodeid 有 3 個變體、各呼叫 2 次：6 列依收集順序排列，``call_index`` 為 0～5（一案一個 pytest session）。"""
    child = _make_child(tmp_path / "child")
    (child / "test_param.py").write_text(_CHILD_PARAM_TESTS, encoding="utf-8")
    prep = _prepare_driver(tmp_path / "prep", log=True)
    argv = [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "test_param.py::test_variants"]
    result = subprocess.run(argv, cwd=str(child), env=prep.env, capture_output=True, text=True, timeout=120,
                            check=False)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "3 passed" in result.stdout
    rows = _rows(prep.log_path)
    assert [row["call_index"] for row in rows] == [0, 1, 2, 3, 4, 5]
    assert [row["argv"][-1] for row in rows] == [
        f"{variant}-{index}" for variant in ("shell", "bcm", "prpl") for index in range(2)], "必須依收集順序串接"
    assert all(row["argv"][-2] == "ping" and row["rc"] == 0 for row in rows)


def test_cli_observation_observe_keyword_only_on_helpers(tmp_path: Path):
    """4 個 helper 都有 keyword-only 的 ``observe``（預設 True）；輪詢 helper 內部呼叫時一律傳 ``observe=False``。"""
    run = _run_driver(tmp_path, "observe_helpers", log=False)
    assert set(run.result["signatures"]) == {"bb_harness.run_cli", "Slice21Daemon.sw", "bb_p7.cli_json",
                                              "bb_l15.run_cli"}
    for name, signature in run.result["signatures"].items():
        assert signature == {"kind": "KEYWORD_ONLY", "default": "True"}, \
            f"{name} 必須有 keyword-only 的 observe: bool = True，實際 {signature!r}"
    # 以替身 run_cli 計數：每個輪詢 helper 至少呼叫一次，且每次都明確傳 observe=False（不是缺省、不是 True）。
    polling = run.result["polling_observe"]
    assert set(polling) == {"bb_p7.wait_state", "Slice21Daemon.wait_state", "Slice21Daemon.wait_command_done"}
    for name, seen in polling.items():
        assert seen and all(value is False for value in seen), f"{name} 內部呼叫必須明確傳 observe=False：{seen!r}"


# ──────────────────────────────────────────────────────────────────────────
# 三、Stage 3 D-PR3：daemon 身分列與 daemon 實作分支（機制設計 r4 §2.③ ID-4、ID-6、ID-7，S-E、S-H、S-J）
# ──────────────────────────────────────────────────────────────────────────

# 替身 daemon：由真正的 harness 啟動路徑以 ``[sys.executable, <bundle>/bin/serialwrapd.py]`` 執行，只回應
# ``health.ping`` 與 ``daemon.stop``，結束前移除自己的 socket。不是 serialwrap daemon，也不開任何 tty。
_STUB_DAEMON_SRC = '''\
import json
import os
import socket
import sys

if os.environ.get("SW_TEST_STUB_EXIT"):
    sys.exit(7)
args = sys.argv[1:]
if "--socket" in args:
    endpoint = args[args.index("--socket") + 1]
elif os.environ.get("SERIALWRAP_TCP_PORT"):
    endpoint = "tcp://127.0.0.1:" + os.environ["SERIALWRAP_TCP_PORT"]
else:
    endpoint = os.path.join(os.environ["SERIALWRAP_RUN_DIR"], "serialwrapd.sock")
if endpoint.startswith("tcp://"):
    host, port = endpoint[len("tcp://"):].rsplit(":", 1)
    server = socket.create_server((host, int(port)))
else:
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(endpoint)
    server.listen()
server.settimeout(60)                       # 最後防線：driver 異常結束時不留殘留行程
stopping = False
try:
    while not stopping:
        conn, _ = server.accept()
        with conn:
            conn.settimeout(10)
            try:
                line = conn.makefile("rb").readline()
            except ConnectionError:         # 啟動探測連上就斷線；Windows 會回 WSAECONNRESET 而不是 EOF
                continue
            if not line:
                continue
            stopping = json.loads(line).get("method") == "daemon.stop"
            conn.sendall(json.dumps({"id": 1, "ok": True}).encode("utf-8") + b"\\n")
finally:
    server.close()
    if not endpoint.startswith("tcp://") and os.path.exists(endpoint):
        os.unlink(endpoint)
'''

_START_DRIVER_SRC = '''\
import atexit
import importlib.util
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

ROOT = Path(os.environ["SW_TEST_REPO"])
WORK = Path(os.environ["SW_TEST_WORKDIR"])
BLACKBOX = ROOT / "tests" / "contract_blackbox"
sys.path[:0] = [str(BLACKBOX), str(BLACKBOX / "slice21"), str(ROOT / "tests")]


class NoPty:
    """FakeTarget 的替身：不開 PTY 或 COM，只給 by-id 連結路徑。"""

    link_path = None

    def start(self, by_id_dir, name="fake-uart0"):
        self.link_path = Path(by_id_dir) / name
        return self.link_path

    def stop(self):
        return None


def pydaemon(root):
    import bb_daemon
    import bb_harness

    if os.name == "nt":
        import harness

        endpoint = f"tcp://127.0.0.1:{harness._free_tcp_port()}"
    else:
        short = tempfile.mkdtemp(prefix="swd-")          # AF_UNIX 路徑上限約 108 bytes
        atexit.register(shutil.rmtree, short, ignore_errors=True)
        endpoint = str(Path(short) / "d.sock")
    d = bb_daemon.PyDaemon(bb_harness.isolated_env(root), profile_dir=root / "profiles", socket=endpoint,
                           lock=root / "daemon" / "serialwrapd.lock")
    d.start()
    return d.proc.pid, d.stop


def slice21(root, **kwargs):
    import harness

    harness._make_target = lambda *args, **target_kwargs: NoPty()
    d = harness.start_daemon(root, **kwargs)
    return d.proc.pid, d.stop


def slice22(root):
    import harness

    harness._make_target = lambda *args, **target_kwargs: NoPty()
    module = sys.modules.get("sw_d3_slice22_conftest")
    if module is None:
        spec = importlib.util.spec_from_file_location("sw_d3_slice22_conftest", BLACKBOX / "slice22" / "conftest.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
    if os.name == "nt":                     # Windows 走 _start_windows：DUT 通道換成替身，不碰 COM 裝置
        os.environ["SW_TEST_COM_PAIR"] = "COM20:COM21"
        os.environ["SW_TEST_DUT_WIRE"] = str(root / "wire.ndjson")
        module._WindowsDutAdapter = lambda wire: NoPty()
    d = module._start(root)
    return d.proc.pid, lambda: module._stop(d)


def p8_swenv(root):
    import p8_fixtures

    env = p8_fixtures.SwEnv(root)
    env.start(targets={})
    return env.daemon_pid, env.close


START = {"pydaemon": pydaemon, "slice21": slice21, "slice22": slice22, "p8_swenv": p8_swenv}[sys.argv[1]]
LOG = os.environ.get("SW_STAGE3_DAEMON_ID_LOG")
RESULT = {"starts": [], "live_daemon_calls": None}


def row_count():
    return len(Path(LOG).read_bytes().splitlines()) if LOG and Path(LOG).is_file() else 0


def start(name, **kwargs):
    before = row_count()
    pid, stop = START(WORK / name, **kwargs)
    try:
        RESULT["starts"].append({"name": name, "pid": pid, "rows": row_count() - before})
    finally:
        stop()


start("plain")

# 第二次啟動另記錄 live_daemon 的 install 參數。第一次啟動之前不碰 realhw，harness 必須自己能 import 它。
deployed = sys.modules.get("realhw.deployed_content")
if deployed is not None:
    real = deployed.live_daemon
    RESULT["live_daemon_calls"] = []

    def spy(pid, install, **kwargs):
        RESULT["live_daemon_calls"].append([pid, None if install is None else os.path.realpath(str(install))])
        return real(pid, install, **kwargs)

    for module in list(sys.modules.values()):
        if getattr(module, "live_daemon", None) is real:
            module.live_daemon = spy
start("spied")

os.environ["SW_TEST_STUB_EXIT"] = "1"
count = row_count()
try:
    START(WORK / "dies")
except Exception as exc:
    RESULT["dead_start"] = {"error": type(exc).__name__, "rows": row_count() - count}
del os.environ["SW_TEST_STUB_EXIT"]

if LOG and sys.argv[1] == "slice21":
    start("auxiliary", role="auxiliary")
print(json.dumps(RESULT))
'''

_IDENTITY_FIELDS = {"pid", "image_path", "image_sha256", "argv", "in_install", "error", "role"}


def _d3_clean_env(**extra: str) -> dict[str, str]:
    return {key: value for key, value in _clean_env(**extra).items()
            if key in extra or not key.startswith("SW_STAGE3_")}


def _d3_starts(root: Path, path: str, bundle: Path, log: Path | None) -> subprocess.CompletedProcess[str]:
    work = root / "work"
    work.mkdir(parents=True)
    driver = root / "driver.py"
    driver.write_text(_START_DRIVER_SRC, encoding="utf-8")
    env = _d3_clean_env(
        SW_TEST_REPO=str(REPO_ROOT), SW_TEST_WORKDIR=str(work), PYTHONDONTWRITEBYTECODE="1",
        SERIALWRAP_AB_LABEL="rust-stub", SERIALWRAP_CLI_EXE=str(bundle / "bin" / "serialwrap"),
        SERIALWRAP_DAEMON_EXE=str(bundle / "bin" / "serialwrapd.py"),
        **({} if log is None else {fb.DAEMON_ID_LOG_ENV: str(log)}),
    )
    return subprocess.run([sys.executable, str(driver), path], cwd=str(work), env=env, capture_output=True,
                          text=True, timeout=300, check=False)


@pytest.mark.parametrize("path", ["pydaemon", "slice21", "slice22", "p8_swenv"])
def test_blackbox_start_paths_write_identity_row(tmp_path: Path, path: str):
    """T-37（ID-4、S-E、S-H）：設了 ``SW_STAGE3_DAEMON_ID_LOG`` 後，四條啟動路徑每啟動一次恰寫一列身分。

    以子程序執行真正的 harness 啟動與停止程式碼，daemon 是只回應 ``health.ping``／``daemon.stop`` 的替身腳本。
    - 對照：未設 env 時同樣能啟動、停止，且不建立任何檔（證明 driver 可用，紅燈不是環境問題）；
    - 列的欄位為 ``live_daemon`` 的量測欄位加 ``role``（未宣告為 under_test）；量測對象是本次啟動的行程，
      ``install`` 是本側 bundle 根；
    - 沒通過 ``health.ping`` 的啟動不寫列；slice21 宣告 ``role="auxiliary"`` 的啟動照樣寫列並帶 role。
    """
    bundle = stage3_fakes.make_bundle(tmp_path / "bundle").resolve()
    script = bundle / "bin" / "serialwrapd.py"
    script.write_text(_STUB_DAEMON_SRC, encoding="utf-8")

    off = _d3_starts(tmp_path / "off", path, bundle, None)
    assert off.returncode == 0, f"{off.stdout}\n{off.stderr}"
    control = json.loads(off.stdout.splitlines()[-1])
    assert [item["name"] for item in control["starts"]] == ["plain", "spied"]
    assert control["dead_start"]["error"] in {"RuntimeError", "DaemonStartError"}
    assert [item for item in tmp_path.rglob("*identity*") if item.suffix == ".ndjson"] == []

    log = tmp_path / "source" / "daemon-identity.ndjson"
    log.parent.mkdir()
    on = _d3_starts(tmp_path / "on", path, bundle, log)
    assert log.is_file(), f"設了 {fb.DAEMON_ID_LOG_ENV} 卻沒有身分列：{on.stdout}\n{on.stderr}"
    assert on.returncode == 0, f"{on.stdout}\n{on.stderr}"
    result = json.loads(on.stdout.splitlines()[-1])
    names = ["plain", "spied", *(["auxiliary"] if path == "slice21" else [])]
    assert [(item["name"], item["rows"]) for item in result["starts"]] == [(name, 1) for name in names]
    assert result["dead_start"]["rows"] == 0

    raw = log.read_bytes()
    assert raw.endswith(b"\n") and b"\r" not in raw
    rows = [json.loads(line) for line in raw.decode("utf-8").splitlines()]
    assert [row["pid"] for row in rows] == [item["pid"] for item in result["starts"]]
    assert [row["role"] for row in rows] == ["auxiliary" if name == "auxiliary" else "under_test" for name in names]
    interpreter = Path(sys.executable).resolve()
    for row in rows:
        assert _IDENTITY_FIELDS <= set(row), row
        assert row["error"] is None and row["in_install"] is False, row
        if os.name == "posix":
            assert row["image_path"] == str(interpreter)
            assert row["image_sha256"] == hashlib.sha256(interpreter.read_bytes()).hexdigest()
            assert row["argv"][:2] == [sys.executable, str(script)]
    assert result["live_daemon_calls"], "身分列必須由 realhw.deployed_content.live_daemon 量測"
    assert result["live_daemon_calls"][0] == [rows[1]["pid"], os.path.realpath(bundle)]


# 啟動即以未捕捉例外結束（rc=1）的替身 daemon：先寫一段超過尾段上限的填充，最後一行是可辨識的例外訊息。
_DIES_WITH_STDERR_SRC = '''\
import sys

sys.stderr.write("填充" * 3000 + "\\n")
sys.stderr.flush()
raise OSError(10048, "替身綁定失敗-v053")
'''

_DEAD_START_DRIVER_SRC = '''\
import json
import os
import sys
from pathlib import Path

ROOT = Path(os.environ["SW_TEST_REPO"])
WORK = Path(os.environ["SW_TEST_WORKDIR"])
sys.path[:0] = [str(ROOT / "tests" / "contract_blackbox")]
import bb_daemon

lock = WORK / "daemon" / "serialwrapd.lock"
lock.parent.mkdir(parents=True)
(lock.parent / "daemon.stderr").write_text("前一個行程留下的輸出-v053\\n", encoding="utf-8")
endpoint = "tcp://127.0.0.1:9" if os.name == "nt" else str(WORK / "none.sock")
d = bb_daemon.PyDaemon(dict(os.environ), profile_dir=WORK / "profiles", socket=endpoint, lock=lock,
                       daemon_command=[sys.executable, os.environ["SW_TEST_DIES"]])
try:
    d.start()
except Exception as exc:
    print(json.dumps({"error": type(exc).__name__, "message": str(exc)}, ensure_ascii=False))
else:
    d.stop()
    print(json.dumps({"error": None}))
'''


def test_bb_daemon_dead_start_reports_stderr_tail(tmp_path: Path):
    """hosted Windows 偶發：``PyDaemon.start()`` 在 daemon 提早結束時只回報 rc，無從判斷死因。

    例外仍須是 ``RuntimeError``（T-37 的 dead_start 斷言依此），訊息帶本次啟動寫入 ``daemon.stderr`` 的結尾：
    含最後的例外行，不含同一檔案裡前一個行程的輸出，長度有上限。
    """
    work = tmp_path / "work"
    work.mkdir()
    dies = tmp_path / "dies.py"
    dies.write_text(_DIES_WITH_STDERR_SRC, encoding="utf-8")
    driver = tmp_path / "driver.py"
    driver.write_text(_DEAD_START_DRIVER_SRC, encoding="utf-8")
    env = _d3_clean_env(SW_TEST_REPO=str(REPO_ROOT), SW_TEST_WORKDIR=str(work), SW_TEST_DIES=str(dies),
                        PYTHONDONTWRITEBYTECODE="1", PYTHONIOENCODING="utf-8")
    proc = subprocess.run([sys.executable, str(driver)], cwd=str(work), env=env, capture_output=True,
                          text=True, encoding="utf-8", timeout=300, check=False)
    assert proc.returncode == 0, f"{proc.stdout}\n{proc.stderr}"
    result = json.loads(proc.stdout.splitlines()[-1])
    assert result["error"] == "RuntimeError", result
    message = result["message"]
    assert "rc=1" in message, message
    assert "OSError" in message and "替身綁定失敗-v053" in message, message
    assert "前一個行程留下的輸出-v053" not in message, message
    assert "填充" * 3000 not in message, "stderr 尾段必須有上限"


_ROLE_PROBE_SRC = '''\
import json
import os
import sys

blackbox = os.path.join(os.environ["SW_TEST_REPO"], "tests", "contract_blackbox")
sys.path[:0] = [blackbox, os.path.dirname(blackbox)]
import bb_harness

print(json.dumps({"label": bb_harness.ab_label(), "is_rust": bb_harness.is_rust(),
                  "daemon_is_rust": bb_harness.daemon_is_rust()}))
'''
# 子程序不需要、而且會讓 harness 寫檔的 adapter 變數。
_ROLE_PROBE_DROP = (REPORT_ENV, CONTEXT_ENV, CLI_LOG_ENV, "SW_STAGE3_INSTANCE_ROOTS", fb.DAEMON_ID_LOG_ENV,
                    fb.SOURCE_BUILD_LOG_ENV)


def _role_probe(tmp_path: Path, selected: dict[str, str]) -> dict[str, Any]:
    env = _d3_clean_env(SW_TEST_REPO=str(REPO_ROOT), PYTHONDONTWRITEBYTECODE="1", **selected)
    result = subprocess.run([sys.executable, "-c", _ROLE_PROBE_SRC], cwd=str(tmp_path), env=env, capture_output=True,
                            text=True, timeout=120, check=False)
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout.splitlines()[-1])


@pytest.mark.parametrize("scenario", ["baseline_python", "candidate_rust", "outside_stage3"])
def test_daemon_is_rust_follows_side_role(tmp_path: Path, scenario: str):
    """T-47（ID-7、S-J）：``bb_harness.daemon_is_rust()`` 依本側實際的 daemon 實作，``is_rust()`` 仍依 CLI label。

    Stage 3 的兩個情境把 adapter 對 A／B 側 pytest 子程序實際傳出的環境變數餵給真正的 ``bb_harness``（兩端一起驗，
    不另釘 implementation 變數的名稱）；兩側 label 都是 ``rust-*``。不在 Stage 3 時兩個函式逐一 label 相同。
    """
    if scenario == "outside_stage3":
        for selected in ({}, {"SERIALWRAP_AB_LABEL": "python-baseline"}, {"SERIALWRAP_AB_LABEL": "rust-1b"},
                         {"SERIALWRAP_AB_LABEL": "rust-x", "SERIALWRAP_DAEMON_EXE": "/nonexistent/serialwrapd.py"},
                         {"SERIALWRAP_AB_LABEL": "python-x", "SERIALWRAP_DAEMON_EXE": "/nonexistent/serialwrapd"}):
            seen = _role_probe(tmp_path, selected)
            assert seen["is_rust"] is selected.get("SERIALWRAP_AB_LABEL", "").startswith("rust"), selected
            assert seen["daemon_is_rust"] is seen["is_rust"], selected
        return

    from tools.stage3 import suites

    repo = tmp_path / "repo"
    _, m = fb.blackbox_manifest(repo, case_ids=[fb.PLAIN_BB], freeze_disposition=True)
    runner, _blackbox, _functest = fb.combined_runner(repo)
    role = scenario.split("_")[0]
    side = next(item for item in m.sides if item.role == role)
    inst = fs.make_instance(m, side, round=1, base_dir=tmp_path / "out")
    outcome = suites.run_side(m, side, inst, run=runner, spawn=runner.spawn, now=lambda: "2026-12-22T00:00:00+00:00",
                              probe=fs.RecordingProbe())
    assert outcome.status == "PASS", outcome.notes
    (call,) = runner.pytest_calls()
    selected = {key: value for key, value in call["env"].items()
                if key.startswith(("SERIALWRAP_", "SW_STAGE3_")) and key not in _ROLE_PROBE_DROP}
    assert selected["SERIALWRAP_AB_LABEL"].startswith("rust")
    assert selected.get(fb.SIDE_ROLE_ENV) == role
    implementation = side.manifest_doc["components"]["daemon"]["implementation"]
    assert implementation == scenario.split("_")[1]

    seen = _role_probe(tmp_path, selected)
    assert seen["is_rust"] is True, "is_rust() 反映 CLI，兩側都是 Rust"
    assert seen["daemon_is_rust"] is (implementation == "rust")


# 在 driver 之前執行：記下本行程啟動的每個 daemon，結束時寫出各自的 returncode（None 表示仍在執行）。
_RECORD_PROCS_SRC = '''\
import atexit
import json
import os
import subprocess

_STARTED = []


class _RecordedPopen(subprocess.Popen):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        _STARTED.append(self)


def _write_started():
    with open(os.environ["SW_TEST_PROCS"], "w", encoding="utf-8") as stream:
        json.dump([proc.poll() for proc in _STARTED], stream)


subprocess.Popen = _RecordedPopen
atexit.register(_write_started)

'''


@pytest.mark.parametrize("path", ["pydaemon", "slice21", "slice22", "p8_swenv"])
def test_blackbox_identity_write_failure_fails_start(tmp_path: Path, path: str):
    """ID-4 的失敗語意：身分列寫不出去時，該次啟動失敗並說明原因，而且不留下 daemon。

    紀錄路徑指到一個目錄，所以寫入必定失敗；同一個 driver 在紀錄可寫時四條路徑都能啟動（見上一個測試）。
    """
    bundle = stage3_fakes.make_bundle(tmp_path / "bundle").resolve()
    (bundle / "bin" / "serialwrapd.py").write_text(_STUB_DAEMON_SRC, encoding="utf-8")
    unwritable = tmp_path / "identity-log-is-a-directory"
    unwritable.mkdir()
    work = tmp_path / "work"
    work.mkdir()
    driver = tmp_path / "driver.py"
    driver.write_text(_RECORD_PROCS_SRC + _START_DRIVER_SRC, encoding="utf-8")
    procs = tmp_path / "procs.json"
    env = _d3_clean_env(
        SW_TEST_REPO=str(REPO_ROOT), SW_TEST_WORKDIR=str(work), SW_TEST_PROCS=str(procs), PYTHONDONTWRITEBYTECODE="1",
        PYTHONIOENCODING="utf-8",       # 下面比對中文訊息，不能隨主機 locale 改變
        SERIALWRAP_AB_LABEL="rust-stub", SERIALWRAP_CLI_EXE=str(bundle / "bin" / "serialwrap"),
        SERIALWRAP_DAEMON_EXE=str(bundle / "bin" / "serialwrapd.py"), **{fb.DAEMON_ID_LOG_ENV: str(unwritable)},
    )
    result = subprocess.run([sys.executable, str(driver), path], cwd=str(work), env=env, capture_output=True,
                            encoding="utf-8", timeout=300, check=False)
    assert result.returncode != 0, f"身分列寫不出去卻照常啟動：{result.stdout}\n{result.stderr}"
    assert "daemon 身分列" in result.stderr, result.stderr
    message = result.stderr.strip().splitlines()[-1]
    assert str(unwritable) not in message, f"失敗訊息只准含受控字串：{message!r}"
    assert json.loads(procs.read_text(encoding="utf-8")) == [0], "第一次啟動就要失敗，而且 daemon 已停止"


# ──────────────────────────────────────────────────────────────────────────
# 四、Stage 3 D-PR3：dev bundle 建置紀錄（S-G）與三個 marker 的規定（ID-7）
# ──────────────────────────────────────────────────────────────────────────

# 子程序 pytest 的 conftest：依路徑載入真正的 tests/contract_blackbox/conftest.py，把它的 hook 與 fixture 併入。
# 子程序的 rootdir 是暫存目錄，所以不會收集到任何真正的黑箱案例。
_CHILD_BLACKBOX_CONFTEST = '''\
import importlib.util
import os
import sys
from pathlib import Path

BLACKBOX = Path(os.environ["SW_TEST_REPO"]) / "tests" / "contract_blackbox"
sys.path[:0] = [str(BLACKBOX), str(BLACKBOX.parent)]
spec = importlib.util.spec_from_file_location("sw_d3_blackbox_conftest", BLACKBOX / "conftest.py")
module = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = module
spec.loader.exec_module(module)
globals().update({name: value for name, value in vars(module).items() if not name.startswith("__")})
'''

# 逐節點記錄結果：deselected 與 skipped 是兩種不同的結論，不能只看計數。
_CHILD_PROBE_PLUGIN = '''\
import json
import os

RESULT = {}


def pytest_deselected(items):
    RESULT.update({item.name: ["deselected", ""] for item in items})


def pytest_runtest_logreport(report):
    if report.when == "call" or report.outcome != "passed":
        reason = report.longrepr[2] if report.skipped else ""
        RESULT[report.nodeid.rsplit("::", 1)[-1]] = [report.outcome, reason]


def pytest_sessionfinish(session):
    with open(os.environ["SW_TEST_OUTCOMES"], "w", encoding="utf-8") as stream:
        json.dump(RESULT, stream)
'''


def _run_blackbox_child(root: Path, tests: str, nodes: list[str], **selected: str) -> tuple[
        subprocess.CompletedProcess[str], dict[str, list[str]]]:
    """在暫存目錄執行一個小型 pytest 專案（載入真正的黑箱 conftest）；回傳行程結果與逐節點 (結論, 原因)。"""
    root.mkdir(parents=True)
    home = root / "home"
    home.mkdir()
    (root / "pytest.ini").write_text("[pytest]\n", encoding="utf-8")
    (root / "conftest.py").write_text(_CHILD_BLACKBOX_CONFTEST, encoding="utf-8")
    (root / "d3_probe.py").write_text(_CHILD_PROBE_PLUGIN, encoding="utf-8")
    (root / "test_child.py").write_text(tests, encoding="utf-8")
    outcomes = root / "outcomes.json"
    env = _d3_clean_env(SW_TEST_REPO=str(REPO_ROOT), SW_TEST_OUTCOMES=str(outcomes), PYTHONDONTWRITEBYTECODE="1",
                        PYTHONIOENCODING="utf-8")
    for key in ("SW_G5_BUNDLE_OLD", "SW_G5_BUNDLE_NEW"):
        env.pop(key, None)
    # HOME 指到暫存目錄，conftest 的 user unit 快照不讀真實使用者目錄；user site 照舊，pytest 才找得到。
    env.update(HOME=str(home), USERPROFILE=str(home), PYTHONUSERBASE=site.getuserbase(), **selected)
    argv = [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "-p", "d3_probe",
            f"--basetemp={root / 'basetemp'}", *[f"test_child.py::{node}" for node in nodes]]
    result = subprocess.run(argv, cwd=str(root), env=env, capture_output=True, encoding="utf-8", timeout=120,
                            check=False)
    return result, json.loads(outcomes.read_text(encoding="utf-8")) if outcomes.is_file() else {}


# 建置器替身：只認得兩個建置指令，依 mkbundle 的 dev bundle 佈局寫出 manifest；其他外部命令一律拒絕。
# 每個 bundle 的 git_revision 各不相同，紀錄若不是取自該 bundle 自己的 manifest 就對不上。
_CHILD_BUNDLE_TESTS = '''\
import hashlib
import json
import os
import subprocess
from pathlib import Path
from types import SimpleNamespace

import bb_l15
from test_s24_update_rollback import cross_stage_bundles  # noqa: F401

VERSIONS = (bb_l15.OLD_BUNDLE_VERSION, bb_l15.NEW_BUNDLE_VERSION)
COMMANDS = []


def make_bundle(root, version, implementation, digit):
    release = Path(root) / "versions" / version
    release.mkdir(parents=True)
    (Path(root) / "bin").mkdir()
    (Path(root) / "bin" / "current-release.json").write_text(json.dumps({"bundle_version": version}), encoding="utf-8")
    (release / "release-manifest.json").write_text(json.dumps({
        "bundle_version": version, "git_revision": digit * 40,
        "components": {"daemon": {"implementation": implementation}}}), encoding="utf-8")


def fake_run(argv, **kwargs):
    argv = [str(item) for item in argv]
    if len(argv) > 1 and argv[1].endswith("prepare_v051_ci_thin_bundles.py"):
        COMMANDS.append("prepare")
        out = Path(argv[argv.index("--out-root") + 1])
        report = {}
        for name, version, digit in zip(("old", "new"), VERSIONS, "ab", strict=True):
            make_bundle(out / name, version, "rust", digit)
            report[name] = {"bundle": str(out / name)}
        return SimpleNamespace(returncode=0, stdout=json.dumps(report), stderr="")
    if argv[0] == "bash" and argv[1].endswith("mkbundle.sh"):
        COMMANDS.append("mkbundle")
        implementation, digit = ("rust", "d") if "--stage" in argv else ("python", "c")
        make_bundle(argv[argv.index("--out") + 1], argv[argv.index("--version-override") + 1], implementation, digit)
        return SimpleNamespace(returncode=0, stdout="", stderr="")
    raise AssertionError(f"測試不得執行外部命令：{argv}")


def fake_verify(bundle, expected, *, target_dir=None):
    COMMANDS.append("verify")
    return {}


subprocess.run = fake_run
bb_l15.verify_bundle = fake_verify


def report(bundles):
    rows = []
    for bundle, version in zip(bundles, VERSIONS, strict=True):
        manifest = (Path(bundle) / "versions" / version / "release-manifest.json").resolve()
        raw = manifest.read_bytes()
        rows.append({"manifest_path": str(manifest), "bundle_manifest_sha256": hashlib.sha256(raw).hexdigest(),
                     "git_revision": json.loads(raw)["git_revision"]})
    Path(os.environ["SW_TEST_RESULT"]).write_text(json.dumps({"rows": rows, "commands": COMMANDS}), encoding="utf-8")


def test_update_bundles(update_bundles):
    assert bb_l15.update_bundles() == update_bundles     # 同一行程第二次取用走記憶，不得再寫紀錄
    report(update_bundles)


def test_cross_stage_bundles(cross_stage_bundles):
    report(cross_stage_bundles)
'''

_SOURCE_BUILD_FIELDS = {"component", "manifest_path", "bundle_manifest_sha256", "git_revision"}
# fixture → (子程序節點, 自己供應的元件, 預期的建置器替身呼叫)
_SOURCE_BUILD_FIXTURES = {
    "update_bundles": ("test_update_bundles", "cli", ["prepare"]),
    "update_bundles_external": ("test_update_bundles", "cli", ["verify", "verify"]),
    "cross_stage_bundles": ("test_cross_stage_bundles", "daemon", ["mkbundle", "mkbundle"]),
}


def _external_bundles(root: Path) -> dict[str, str]:
    """預先建好的雙版本 bundle（``SW_G5_BUNDLE_OLD``／``SW_G5_BUNDLE_NEW``）；佈局同 mkbundle 的 dev bundle。"""
    selected = {}
    versions = ("0.4.1", (REPO_ROOT / "VERSION").read_text(encoding="utf-8").strip())
    for name, version, digit in zip(("OLD", "NEW"), versions, "ef", strict=True):
        release = root / name / "versions" / version
        release.mkdir(parents=True)
        (release / "release-manifest.json").write_text(
            json.dumps({"bundle_version": version, "git_revision": digit * 40}), encoding="utf-8")
        selected[f"SW_G5_BUNDLE_{name}"] = str(root / name)
    return selected


@pytest.mark.parametrize("fixture", list(_SOURCE_BUILD_FIXTURES))
def test_source_build_fixture_writes_log(tmp_path: Path, fixture: str):
    """C-5（S-G、DP-12）：建置或載入 dev bundle 的 fixture 對每個 bundle 寫一列建置紀錄，元件為自己供應的那一個。

    執行真正的 fixture，只有建置器與 ``verify_bundle`` 換成替身。
    - 對照：沒設 ``SW_STAGE3_SOURCE_BUILD_LOG`` 時 fixture 照常供應 bundle，不寫任何紀錄；
    - ``git_revision`` 與 SHA 取自各 bundle 自己的 manifest（兩個 bundle 的值不同）；
    - 載入預建 bundle 時，第二個行程（``pidns_rig`` 的巢狀 pytest）接在同一份紀錄後面，不得讓同一個 manifest 出現兩列：
      消費端拒收重複的 ``manifest_path``。
    """
    node, component, commands = _SOURCE_BUILD_FIXTURES[fixture]
    selected = _external_bundles(tmp_path / "prebuilt") if fixture == "update_bundles_external" else {}
    log = tmp_path / "source" / "source-build.ndjson"
    log.parent.mkdir()

    def supply(name: str, **extra: str) -> list[dict[str, str]]:
        result_path = tmp_path / f"{name}.json"
        result, outcomes = _run_blackbox_child(tmp_path / name, _CHILD_BUNDLE_TESTS, [node],
                                               SW_TEST_RESULT=str(result_path), **selected, **extra)
        assert outcomes == {node: ["passed", ""]}, f"{result.stdout}\n{result.stderr}"
        assert result.returncode == 0, f"{result.stdout}\n{result.stderr}"
        supplied = json.loads(result_path.read_text(encoding="utf-8"))
        assert supplied["commands"] == commands
        return supplied["rows"]

    supply("off")
    assert list(tmp_path.rglob("*.ndjson")) == [], "沒設環境變數時不得寫紀錄"

    expected = [{"component": component, **row} for row in supply("on", **{fb.SOURCE_BUILD_LOG_ENV: str(log)})]
    assert log.is_file(), f"設了 {fb.SOURCE_BUILD_LOG_ENV} 卻沒有建置紀錄"
    assert len({row["git_revision"] for row in expected}) == 2

    def rows() -> list[dict[str, Any]]:
        raw = log.read_bytes()
        assert raw.endswith(b"\n") and b"\r" not in raw
        found = [json.loads(line) for line in raw.decode("utf-8").splitlines()]
        assert all(set(row) == _SOURCE_BUILD_FIELDS for row in found), found
        return found

    assert rows() == expected
    if selected:
        supply("nested", **{fb.SOURCE_BUILD_LOG_ENV: str(log)})
        assert rows() == expected


_CHILD_MARKER_TESTS = '''\
import pytest


@pytest.mark.rust_only
def test_rust_only():
    pass


@pytest.mark.rust_daemon_only
def test_rust_daemon_only():
    pass


@pytest.mark.needs_py_daemon
def test_needs_py_daemon():
    pass


def test_unmarked():
    pass
'''

_MARKER_COLUMNS = ("rust_only", "rust_daemon_only", "needs_py_daemon")
# 不在 Stage 3：CLI label（None 為未設）→ 三個 marker 的現況。
_MARKERS_OUTSIDE_STAGE3 = {
    None: ("skipped", "passed", "passed"),
    "python-baseline": ("skipped", "passed", "passed"),
    "rust-1b": ("passed", "deselected", "passed"),
    "rust-x": ("passed", "passed", "passed"),
}
# Stage 3：（side role, 本側 daemon implementation）→ 設計 ID-7 的規定；兩側 label 都是 rust-*。後兩列不是正式配置，
# 用來分辨判定依據是 side role 還是 daemon implementation。
_MARKERS_IN_STAGE3 = {
    ("baseline", "python"): ("skipped", "deselected", "passed"),
    ("candidate", "rust"): ("passed", "passed", "skipped"),
    ("candidate", "python"): ("passed", "deselected", "passed"),
    ("baseline", "rust"): ("skipped", "passed", "skipped"),
}


@pytest.fixture(scope="module")
def marker_run(tmp_path_factory: pytest.TempPathFactory):
    """以指定的環境變數跑一次子程序 pytest（四個節點）；同一組環境變數在本模組只跑一次。"""
    root = tmp_path_factory.mktemp("d3-markers")
    cli = root / "bin" / "serialwrap"
    cli.parent.mkdir()
    cli.write_bytes(b"\x7fELF-stub\n")
    nodes = ["test_unmarked", *[f"test_{marker}" for marker in _MARKER_COLUMNS]]
    done: dict[tuple[tuple[str, str], ...], Any] = {}

    def run(**selected: str) -> tuple[subprocess.CompletedProcess[str], dict[str, list[str]]]:
        if selected.get("SERIALWRAP_AB_LABEL", "").startswith("rust"):
            selected["SERIALWRAP_CLI_EXE"] = str(cli)
        key = tuple(sorted(selected.items()))
        if key not in done:
            done[key] = _run_blackbox_child(root / f"run{len(done)}", _CHILD_MARKER_TESTS, nodes, **selected)
        return done[key]

    return run


@pytest.mark.parametrize("marker", _MARKER_COLUMNS)
def test_stage3_marker_rules(marker_run: Any, marker: str):
    """C-6（ID-7）：Stage 3 內 ``rust_only`` 依 side role，另外兩個 marker 依本側 daemon implementation。

    先核對不在 Stage 3 時與現況相同，再核對 Stage 3 的規定。每次執行都有一個不帶 marker 的對照節點必須通過，
    所以不會把整個 session 沒跑起來當成 deselect 或 skip。
    """
    column = _MARKER_COLUMNS.index(marker)

    def seen(**selected: str) -> str:
        result, outcomes = marker_run(**selected)
        detail = f"{selected}\n{result.stdout}\n{result.stderr}"
        assert result.returncode == 0, detail
        assert outcomes["test_unmarked"] == ["passed", ""], detail
        outcome, reason = outcomes[f"test_{marker}"]
        assert bool(reason) == (outcome == "skipped"), detail
        if outcome == "skipped" and marker == "rust_only":
            assert reason == "Skipped: rust-only contract"      # A/B 比較器以這個原因辨識合法的 skip
        return outcome

    for label, expected in _MARKERS_OUTSIDE_STAGE3.items():
        selected = {} if label is None else {"SERIALWRAP_AB_LABEL": label}
        assert seen(**selected) == expected[column], f"不在 Stage 3：label={label}"
    for (role, implementation), expected in _MARKERS_IN_STAGE3.items():
        selected = {"SERIALWRAP_AB_LABEL": "rust-x", fb.SIDE_ROLE_ENV: role,
                    fb.DAEMON_IMPLEMENTATION_ENV: implementation}
        assert seen(**selected) == expected[column], f"Stage 3：{role} {implementation}"


@pytest.mark.parametrize("selected", [
    {fb.SIDE_ROLE_ENV: "baseline"},
    {fb.DAEMON_IMPLEMENTATION_ENV: "python"},
    {fb.SIDE_ROLE_ENV: "A", fb.DAEMON_IMPLEMENTATION_ENV: "python"},
    {fb.SIDE_ROLE_ENV: "candidate", fb.DAEMON_IMPLEMENTATION_ENV: "Rust"},
    {fb.DAEMON_ID_LOG_ENV: "unused.ndjson"},
    {"SW_STAGE3_DAEMON_PAIR_MANIFEST": "unused.json"},
], ids=["role-only", "implementation-only", "unknown-role", "unknown-implementation", "identity-log-only",
        "pair-manifest-only"])
def test_stage3_side_incomplete_is_rejected(marker_run: Any, selected: dict[str, str]):
    """ID-7 的 fail-closed：處於 Stage 3 卻缺 side role 或 daemon implementation（或值不認得）時，不退回 CLI label 猜測。

    兩側 label 都是 ``rust-*``，退回 label 會把 A 側的 Python daemon 當成 Rust，所以整個 session 必須以用法錯誤結束。
    """
    result, outcomes = marker_run(SERIALWRAP_AB_LABEL="rust-x", **selected)
    assert result.returncode == int(pytest.ExitCode.USAGE_ERROR), f"{result.stdout}\n{result.stderr}"
    assert outcomes == {}, "判定不了本側身分時不得執行任何案例"
    assert fb.SIDE_ROLE_ENV in result.stderr + result.stdout
