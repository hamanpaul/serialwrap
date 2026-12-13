"""Rust CI workflow 與 Stage 1A 出口 gate 結構測試（P3-T19）。

以 PyYAML 解析 .github/workflows/rust.yml 與 .github/workflows/tests.yml，
驗證 CI workflow 結構、雙平台 job 定義、依序步驟、固定版本與安全限制（無 continue-on-error）。
另以 .github/workflows/release.yml 驗證發布前的測試 gate 與 tests.yml 同樣拆成兩個平行 job，且 publish 在任一測試 job
失敗時不執行（擁有者 2026-12-13 裁決，見 `_assert_release_publish_split`）。
"""

from __future__ import annotations

import ast
import copy
import json
import re
from pathlib import Path
from typing import Any

import pytest
import yaml

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parents[1]
RUST_YML = REPO_ROOT / ".github" / "workflows" / "rust.yml"
TESTS_YML = REPO_ROOT / ".github" / "workflows" / "tests.yml"
RELEASE_YML = REPO_ROOT / ".github" / "workflows" / "release.yml"

# rust-linux job 中必須依序出現的命令字串
RUST_LINUX_REQUIRED_COMMANDS = [
    "python3 scripts/rust/check_cfg_boundary.py",
    "python3 scripts/rust/check_dep_direction.py",
    "cargo check --workspace --all-targets",
    "cargo test --workspace --all-features --no-fail-fast",
    "python3 scripts/rust/gen_error_codes.py --check",
    "SW_REQUIRE_CARGO=1 python3 -m pytest -q tests/test_rust_*.py",
    "scripts/rust/mkbundle.sh --dev --out target/dev-bundle",
    "mkdir -p /mnt/sw-tmp/pt",
    (
        "SW_RESOURCE_REPORT=$PWD/target/ci-blackbox/stage1a-resource-report.json "
        "SERIALWRAP_CLI_EXE=$PWD/target/dev-bundle/bin/serialwrap "
        "SERIALWRAP_AB_LABEL=rust-1a "
        "python3 -m pytest -q tests/contract_blackbox/test_cli_no_delegation.py "
        '-m "rust_only" '
        "--confcutdir=tests/contract_blackbox -p no:cacheprovider --basetemp=/mnt/sw-tmp/pt/stage1a "
        "--junitxml=target/ci-blackbox/junit-stage1a.xml"
    ),
    "scripts/rust/mkbundle.sh --release-bundle --stage 2 --profile release --out target/s24-bundle",
    "source scripts/rust/gate_prereqs.sh --ci",
    (
        "SW_RESOURCE_REPORT=$PWD/target/ci-blackbox/resource-report.json "
        "SERIALWRAP_CLI_EXE=\"$S24_BUNDLE_VERSION_ROOT/bin/serialwrap\" "
        "SERIALWRAP_DAEMON_EXE=\"$S24_BUNDLE_VERSION_ROOT/bin/serialwrapd\" "
        "SW_BUNDLE=\"$SW_BUNDLE\" SERIALWRAP_AB_LABEL=rust-linux "
        "python3 -m pytest -q tests/contract_blackbox "
        '-m "core_portable or posix_only" '
        "--confcutdir=tests/contract_blackbox -p no:cacheprovider --basetemp=/mnt/sw-tmp/pt/stage2 -o tmp_path_retention_policy=failed "
        "--junitxml=target/ci-blackbox/junit.xml"
    ),
    (
        "SERIALWRAP_CLI_EXE=$PWD/target/dev-bundle/bin/serialwrap "
        "python3 func-test/runner.py --mode pty --case sm-01-attach-to-ready"
    ),
]


def _load_yaml(path: Path) -> dict[str, Any]:
    """載入 YAML 檔並確保根節點為 mapping。若檔案不存在則觸發斷言失敗。"""
    assert path.is_file(), f"工作流程檔案不存在: {path}"
    with open(path, "r", encoding="utf-8") as f:
        data = yaml.safe_load(f)
    assert isinstance(data, dict), f"{path} 根節點必須是 mapping"
    return data


def _assert_runs_after_earlier_failure(step: dict[str, Any], where: str) -> None:
    """步驟必須在前面步驟失敗時仍執行（`!cancelled()` 取代預設的 `success()`），且不得以 continue-on-error 放行。

    PR #278 十輪審查：步驟串行、前一個紅就不跑後面，一輪只露一層。`!cancelled()` 不改變失敗步驟的結論，
    job 仍以失敗結束；`always()` 會連取消也照跑，不作為替代。
    """
    name = step.get("name", step.get("uses", "?"))
    cond = str(step.get("if", ""))
    assert "!cancelled()" in cond, f"{where} 的步驟 {name!r} 必須帶 if: !cancelled()（前面步驟失敗時仍執行）：{cond!r}"
    assert "always()" not in cond, f"{where} 的步驟 {name!r} 不得改用 always()：{cond!r}"
    assert "continue-on-error" not in step, f"{where} 的步驟 {name!r} 不得設定 continue-on-error"


def _call_name(node: ast.AST) -> str:
    """`f(...)`／`a.b(...)` 的被呼叫名稱（`f`／`a.b`）；其他節點回空字串。"""
    if not isinstance(node, ast.Call):
        return ""
    try:
        return ast.unparse(node.func)
    except Exception:  # pragma: no cover - ast.unparse 對合法 AST 不會失敗
        return ""


def _assert_supervision_restart_sync_points(source: str) -> None:
    """`test_stop_during_push_flushes_wal` 的三個 DUT RX 靜定同步點與位移判準（以 AST 的執行順序檢查，不釘字面次數／位置）。

    要保護的意圖（PR #278 第 7、8 輪）：
    1. 停機後先等 DUT RX 靜定，才取樣「已收到的 chunk」基線；
    2. 重啟前再等一次靜定並記下 DUT RX 位移；
    3. 重啟後保留 ≥1 秒觀察窗、再等一次靜定，判定只看該位移之後才到 DUT 的 bytes。
    測試內多加或少加其他呼叫、改註解、改排版都不影響本檢查；拿掉任何一個同步點或改回整段 rx_log 判定才會失敗。
    """
    tree = ast.parse(source)
    func = next(
        (n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "test_stop_during_push_flushes_wal"),
        None,
    )
    assert func is not None, "test_s24_supervision_systemd.py 缺少 test_stop_during_push_flushes_wal"

    def pos(node: ast.AST) -> tuple[int, int]:
        return (node.lineno, node.col_offset)

    calls = sorted((n for n in ast.walk(func) if isinstance(n, ast.Call)), key=pos)
    assigns = sorted((n for n in ast.walk(func) if isinstance(n, ast.Assign)), key=pos)
    settles = [c for c in calls if _call_name(c) == "_settled_rx_len"]

    stop = next((c for c in calls if _call_name(c) == "transient_unit.stop"), None)
    assert stop is not None, "測試必須呼叫 transient_unit.stop()"
    restart = next((c for c in calls if _call_name(c) == "transient_unit.start" and pos(c) > pos(stop)), None)
    assert restart is not None, "停機後必須以 transient_unit.start() 重啟"

    # 1. 停機後的 chunk 基線（讀 shell_target.commands() 的第一個賦值）之前，已有一次靜定等待。
    baseline = next(
        (a for a in assigns if pos(stop) < pos(a) < pos(restart)
         and any(_call_name(c) == "shell_target.commands" for c in ast.walk(a.value))),
        None,
    )
    assert baseline is not None, "停機後、重啟前必須以 shell_target.commands() 取樣已收到的 chunk 基線"
    assert any(pos(stop) < pos(c) < pos(baseline) for c in settles), (
        "重啟前的 no-auto-resend 基線必須在停機後 DUT RX 靜定才取樣"
    )

    # 2. 基線之後、重啟之前，把靜定後的 DUT RX 長度記到一個名稱（位移）。
    offset_assign = next(
        (a for a in assigns if pos(baseline) < pos(a) < pos(restart)
         and _call_name(a.value) == "_settled_rx_len"
         and len(a.targets) == 1 and isinstance(a.targets[0], ast.Name)),
        None,
    )
    assert offset_assign is not None, "重啟前必須再等一次 DUT RX 靜定並記下位移"
    offset_name = offset_assign.targets[0].id

    # 3. 重啟後：≥1 秒觀察窗 → 靜定 → 只取位移之後的 bytes 判定。
    sleep = next(
        (c for c in calls if pos(c) > pos(restart) and _call_name(c) == "time.sleep"
         and c.args and isinstance(c.args[0], ast.Constant)
         and isinstance(c.args[0].value, (int, float)) and c.args[0].value >= 1.0),
        None,
    )
    assert sleep is not None, "重啟後須保留至少 1 秒的 no-auto-resend 觀察窗"
    settle_after = next((c for c in settles if pos(c) > pos(sleep)), None)
    assert settle_after is not None, "重啟後的觀察窗之後須排空 DUT RX 再判定"

    def is_offset_slice(node: ast.AST) -> bool:
        return (
            isinstance(node, ast.Subscript)
            and _call_name(node.value) == "shell_target.rx_log"
            and isinstance(node.slice, ast.Slice)
            and isinstance(node.slice.lower, ast.Name) and node.slice.lower.id == offset_name
            and node.slice.upper is None
        )

    sliced = next(
        (a for a in assigns if pos(a) > pos(settle_after) and is_offset_slice(a.value)
         and len(a.targets) == 1 and isinstance(a.targets[0], ast.Name)),
        None,
    )
    assert sliced is not None, "重啟後判定須只看重啟前 DUT RX 位移之後的 bytes"
    sliced_name = sliced.targets[0].id
    sentinel_asserts = [
        n for n in ast.walk(func)
        if isinstance(n, ast.Assert) and pos(n) > pos(sliced)
        and any(isinstance(c, ast.Constant) and c.value == b"SW_XFER_CHUNK" for c in ast.walk(n.test))
    ]
    assert sentinel_asserts, "重啟後必須斷言 chunk sentinel 不出現"
    for node in sentinel_asserts:
        names = {c.id for c in ast.walk(node.test) if isinstance(c, ast.Name)}
        assert sliced_name in names, "chunk sentinel 的判定對象必須是位移之後的 bytes，不得改回整段 rx_log"

    # issue 282：停機後輸入列必須已收尾，重啟殘留四項都採零容忍硬斷言。
    assertions = {
        ast.dump(node.test, include_attributes=False)
        for node in ast.walk(func) if isinstance(node, ast.Assert)
    }
    strict_expressions = (
        'not rx_at_restart or rx_at_restart.endswith(b"\\n")',
        'residue["residual_input_bytes"] == 0',
        'residue["residual_submitted_after_restart"] is False',
        'residue["extra_chunk_commands"] == 0',
        'residue["prompt_unavailable_seen"] is False',
    )
    for expression in strict_expressions:
        expected = ast.dump(ast.parse(expression, mode="eval").body, include_attributes=False)
        assert expected in assertions, f"停止後殘留判準必須保留嚴格斷言：{expression}"
    calls = [node for node in ast.walk(func) if isinstance(node, ast.Call)]
    assert not any(_call_name(node) == "warnings.warn" for node in calls), "issue 282 判準不得降級為 warning"
    loose_bound = ast.dump(
        ast.parse('residue["extra_chunk_commands"] <= 1', mode="eval").body,
        include_attributes=False,
    )
    assert loose_bound not in assertions, "issue 282 不得接受一個額外 chunk"


def test_restart_residue_report_with_fake_observations():
    """以替身 bytes／command list 驗證殘留 helper，不啟動 daemon 或 DUT。"""
    source = (REPO_ROOT / "tests/contract_blackbox/test_s24_supervision_systemd.py").read_text(encoding="utf-8")
    tree = ast.parse(source)
    helper = next(
        (node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name == "_restart_residue_report"),
        None,
    )
    assert helper is not None, "test_s24_supervision_systemd.py 缺少純計算 helper"
    namespace: dict[str, Any] = {}
    module = ast.Module(body=[helper], type_ignores=[])
    exec(compile(module, "test_s24_supervision_systemd.py", "exec"), namespace)
    report = namespace["_restart_residue_report"]

    clean = report(b"chunk\n", b"\n$ ", 2, ["SW_XFER_CHUNK_0", "SW_XFER_CHUNK_1"], [])
    assert clean["residual_input_bytes"] == 0
    assert clean["residual_submitted_after_restart"] is False
    assert clean["extra_chunk_commands"] == 0
    assert clean["prompt_unavailable_seen"] is False

    dirty = report(
        b"chunk\nprintf '%s' 'partial", b"\n$ ", 2,
        ["SW_XFER_CHUNK_0", "SW_XFER_CHUNK_1", "SW_XFER_CHUNK_2"], ["PROMPT_UNAVAILABLE"],
    )
    assert dirty["residual_input_bytes"] > 0
    assert dirty["residual_submitted_after_restart"] is True
    assert dirty["extra_chunk_commands"] == 1
    assert dirty["prompt_unavailable_seen"] is True

    cleared = report(b"chunk\nprintf '%s' 'partial", b"\x15\n$ ", 2,
                     ["SW_XFER_CHUNK_0", "SW_XFER_CHUNK_1"], [])
    assert cleared["residual_submitted_after_restart"] is False


def test_midline_blackbox_cutpoint_matches_unquoted_chunk_prefix():
    source = (REPO_ROOT / "tests/contract_blackbox/test_s24_supervision_systemd.py").read_text(encoding="utf-8")
    expected_prefix = "rb\"printf '%s' [A-Za-z0-9+/=]+\""
    old_prefix = "b\"printf '%s' '"
    assert expected_prefix in source
    assert old_prefix not in source


def test_rust_workflow_exists_and_triggers_on_pull_request():
    """驗證 .github/workflows/rust.yml 存在且觸發條件含 pull_request。"""
    doc = _load_yaml(RUST_YML)
    # PyYAML 將未加引號的 on: 解析為布林 True（YAML 1.1 規範）
    on_trigger = doc.get("on") if "on" in doc else doc.get(True)
    assert on_trigger is not None, "rust.yml 缺少 'on' 觸發條件"
    if isinstance(on_trigger, list):
        assert "pull_request" in on_trigger, f"'on' 觸發條件未包含 pull_request: {on_trigger}"
    elif isinstance(on_trigger, dict):
        assert "pull_request" in on_trigger, f"'on' 觸發條件未包含 pull_request: {list(on_trigger.keys())}"
    elif isinstance(on_trigger, str):
        assert on_trigger == "pull_request", f"'on' 觸發條件未包含 pull_request: {on_trigger}"
    else:
        pytest.fail(f"無法解析的 'on' 觸發條件型態: {type(on_trigger)}")


def test_rust_linux_job_toolchain_and_python():
    """驗證 rust-linux job 之 toolchain 釘為 1.96.1（含 Windows target 與 mingw）且 Python 釘為 3.12.3。"""
    doc = _load_yaml(RUST_YML)
    jobs = doc.get("jobs", {})
    assert "rust-linux" in jobs, "rust.yml 缺少 'rust-linux' job"
    job = jobs["rust-linux"]
    assert job.get("runs-on") == "ubuntu-24.04", f"rust-linux runs-on 必須為 ubuntu-24.04（setup-python 3.12.3）: {job.get('runs-on')}"

    steps = job.get("steps", [])
    assert steps, "rust-linux job 缺少 steps"

    job_str = yaml.dump(job)
    # toolchain 1.96.1
    assert "1.96.1" in job_str, "rust-linux 必須安裝/指定 toolchain 1.96.1"
    assert "x86_64-pc-windows-gnu" in job_str, "rust-linux 必須含 x86_64-pc-windows-gnu target"
    assert "gcc-mingw-w64-x86-64" in job_str, "rust-linux 必須安裝 gcc-mingw-w64-x86-64"

    # Python 3.12.3
    assert "3.12.3" in job_str, "rust-linux 必須指定 Python 3.12.3"
    assert "pyyaml" in job_str.lower(), "rust-linux 必須安裝 PyYAML"
    assert "pytest" in job_str.lower(), "rust-linux 必須安裝 pytest"
    assert "jsonschema" in job_str.lower(), "rust-linux 必須安裝 jsonschema"


def test_rust_linux_job_ordered_commands():
    """驗證 rust-linux 的步驟依序含指定命令字串（逐項 in 斷言）。"""
    doc = _load_yaml(RUST_YML)
    job = doc.get("jobs", {}).get("rust-linux", {})
    steps = job.get("steps", [])
    assert steps, "rust-linux job 缺少 steps"

    # 驗證 Windows target linker 注入
    job_str = yaml.dump(job)
    assert "CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER" in job_str, (
        "rust-linux 必須注入 CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER"
    )

    step_runs = [step.get("run", "") for step in steps if isinstance(step, dict) and "run" in step]

    # 逐項 in 斷言與順序檢查
    current_step_idx = 0
    current_char_offset = 0

    for cmd in RUST_LINUX_REQUIRED_COMMANDS:
        # 逐項 in 斷言：命令必須出現在某個步驟中
        assert any(cmd in r for r in step_runs), f"命令 {cmd!r} 未在 rust-linux steps 中出現"

        # 順序檢查：命令必須依序出現
        found = False
        for step_idx in range(current_step_idx, len(step_runs)):
            text = step_runs[step_idx]
            start_pos = current_char_offset if step_idx == current_step_idx else 0
            pos = text.find(cmd, start_pos)
            if pos != -1:
                current_step_idx = step_idx
                current_char_offset = pos + len(cmd)
                found = True
                break
        assert found, f"命令 {cmd!r} 未在 rust-linux steps 中依序找到"

    # 一輪露出全部（PR #278）：第一個檢查步驟之後的每個 run 步驟，在前面步驟失敗時仍須執行。
    first_check = next(i for i, step in enumerate(steps) if "check_cfg_boundary.py" in str(step.get("run", "")))
    later_runs = [step for step in steps[first_check + 1:] if isinstance(step, dict) and "run" in step]
    assert len(later_runs) >= 13, f"rust-linux 檢查步驟數量異常：{len(later_runs)}"
    for step in later_runs:
        _assert_runs_after_earlier_failure(step, "rust-linux")
    cargo_test = next(r for r in step_runs if "cargo test --workspace" in r)
    assert "--no-fail-fast" in cargo_test, "Linux cargo test 必須帶 --no-fail-fast（一個 test binary 紅時仍跑完其餘）"

    # systemd stop 後須等 DUT PTY relay 排空停機前已送出的 TX，才能建立重啟前基線（黑箱步驟所跑測試的同步點）。
    _assert_supervision_restart_sync_points(
        (REPO_ROOT / "tests/contract_blackbox/test_s24_supervision_systemd.py").read_text(encoding="utf-8")
    )


def test_rust_windows_hosted_job():
    """驗證 rust-windows-hosted 的 runs-on 為 windows-latest 且步驟含 cargo test --workspace。"""
    doc = _load_yaml(RUST_YML)
    jobs = doc.get("jobs", {})
    assert "rust-windows-hosted" in jobs, "rust.yml 缺少 'rust-windows-hosted' job"
    job = jobs["rust-windows-hosted"]
    assert job.get("runs-on") == "windows-latest", (
        f"rust-windows-hosted runs-on 必須為 windows-latest: {job.get('runs-on')}"
    )

    steps = job.get("steps", [])
    assert steps, "rust-windows-hosted 缺少 steps"
    step_runs = [step.get("run", "") for step in steps if isinstance(step, dict) and "run" in step]
    assert any("cargo test --workspace" in r for r in step_runs), (
        "rust-windows-hosted 步驟必須包含 'cargo test --workspace'"
    )
    assert any("cargo test --workspace --no-fail-fast" in r for r in step_runs), (
        "rust-windows-hosted 的 cargo test 必須帶 --no-fail-fast"
    )
    # cargo test 紅時仍執行 release 建置與匯入 DLL 檢查（一輪露出全部，PR #278）。
    imports_step = next(step for step in steps if "check_win_imports.py" in str(step.get("run", "")))
    _assert_runs_after_earlier_failure(imports_step, "rust-windows-hosted")


def test_rust_windows_com_job():
    """驗證 rust-windows-com 的 runs-on 含 self-hosted 且 if: 條件含 run-windows-com。"""
    doc = _load_yaml(RUST_YML)
    jobs = doc.get("jobs", {})
    assert "rust-windows-com" in jobs, "rust.yml 缺少 'rust-windows-com' job"
    job = jobs["rust-windows-com"]

    runs_on = job.get("runs-on")
    if isinstance(runs_on, list):
        assert "self-hosted" in runs_on, f"rust-windows-com runs-on 必須包含 'self-hosted': {runs_on}"
    elif isinstance(runs_on, str):
        assert "self-hosted" in runs_on, f"rust-windows-com runs-on 必須包含 'self-hosted': {runs_on}"
    else:
        pytest.fail(f"無法識別的 runs-on 型態: {type(runs_on)}")

    if_cond = job.get("if")
    assert if_cond is not None, "rust-windows-com 缺少 if: 條件保護"
    assert "run-windows-com" in str(if_cond), (
        f"rust-windows-com 的 if: 條件必須包含 'run-windows-com'（自架 runner 安全保護）: {if_cond}"
    )


# tests.yml 兩個平行的全套 pytest job（擁有者 2026-12-12 裁決：兩遍串在同一 job 會超過 GitHub hosted 的 6 小時上限）。
PYTEST_FULL = "python3 -m pytest -q tests/"
RE2_MARKERS = ("re2", "redos")


def _full_pytest_steps(job: dict[str, Any]) -> list[int]:
    return [i for i, step in enumerate(job.get("steps", [])) if PYTEST_FULL in str(step.get("run", ""))]


def _step_text_without_name(step: dict[str, Any]) -> str:
    """步驟的可執行內容（run／env／with／uses／if），不含 name：name 允許寫「無 re2」這類說明文字。"""
    return json.dumps({k: v for k, v in step.items() if k != "name"}, ensure_ascii=False, sort_keys=True)


def _assert_tests_pytest_split(doc: dict[str, Any]) -> None:
    """tests.yml 的 pytest／pytest-re2 兩個平行 job 的結構不變式（拆分前由單一 job 內兩遍保證）。

    1. 兩個 job 都存在，彼此沒有 `needs`（平行、互不阻擋，PR #278「第一遍紅時第二遍仍跑」自然成立）。
    2. 兩個 job 的 pytest 命令列逐字相同（覆蓋不變）；每個 job 恰好一個全套步驟、不帶條件。
    3. google-re2 只在 pytest-re2 於 pytest 前安裝；pytest 從頭到尾不出現 re2／redos。
    4. 證據索引檢查與兩個鎖檢查只在 pytest、都排在全套 pytest 之後並維持 `!cancelled()`（PR #278）。
    5. 兩個 job 的 job／步驟都沒有 continue-on-error。
    """
    jobs = doc.get("jobs", {})
    assert "pytest" in jobs, "tests.yml 缺少無 re2 的 pytest job"
    assert "pytest-re2" in jobs, "tests.yml 缺少有 re2 的 pytest-re2 job（兩遍不得再串在同一 job）"
    base, re2 = jobs["pytest"], jobs["pytest-re2"]
    base_steps, re2_steps = base["steps"], re2["steps"]

    # 1. 平行：任一方向都不得有 needs。
    for name, job in (("pytest", base), ("pytest-re2", re2)):
        assert "needs" not in job, f"{name} 不得有 needs（兩個 job 必須平行、互不阻擋）：{job.get('needs')!r}"

    # 5. 沒有 continue-on-error（job 層與步驟層）。
    for name, job in (("pytest", base), ("pytest-re2", re2)):
        assert "continue-on-error" not in job, f"{name} 不得設定 continue-on-error"
        for step in job["steps"]:
            assert "continue-on-error" not in step, f"{name} 的步驟 {step.get('name', step.get('uses'))!r} 不得設定 continue-on-error"

    # 兩個 job 的觸發條件、runner 與其餘 job 層設定（env／timeout-minutes／strategy…）、checkout、setup-python、測試相依逐字相同。
    assert base.get("if") == re2.get("if") == "github.event.action != 'labeled'", (base.get("if"), re2.get("if"))
    assert base.get("runs-on") == re2.get("runs-on") == "ubuntu-24.04", (base.get("runs-on"), re2.get("runs-on"))
    assert {k: v for k, v in base.items() if k != "steps"} == {k: v for k, v in re2.items() if k != "steps"}, (
        "pytest-re2 與 pytest 的 job 層設定（steps 以外）必須相同，不得以 env／timeout 等造成兩遍差異"
    )
    for uses in ("actions/checkout@", "actions/setup-python@"):
        base_step = next(s for s in base_steps if str(s.get("uses", "")).startswith(uses))
        re2_step = next((s for s in re2_steps if str(s.get("uses", "")).startswith(uses)), None)
        assert re2_step == base_step, f"pytest-re2 的 {uses} 步驟必須與 pytest 相同：{re2_step!r} != {base_step!r}"
    base_deps = next(s for s in base_steps if "pip install" in str(s.get("run", "")))
    re2_deps = next((s for s in re2_steps if "pip install" in str(s.get("run", ""))), None)
    assert re2_deps is not None and re2_deps["run"] == base_deps["run"], "pytest-re2 的測試相依安裝必須與 pytest 逐字相同"
    assert {k: v for k, v in re2_deps.items() if k != "name"} == {k: v for k, v in base_deps.items() if k != "name"}, (
        "pytest-re2 的測試相依安裝步驟（run 以外的 if／env 等）必須與 pytest 相同"
    )

    # 2. 命令列逐字相同；每個 job 恰好一個全套 pytest、不得帶條件。
    base_runs, re2_runs = _full_pytest_steps(base), _full_pytest_steps(re2)
    assert len(base_runs) == 1, f"pytest 必須恰有一個全套 pytest 步驟（兩遍已拆成平行 job）：{base_runs}"
    assert len(re2_runs) == 1, f"pytest-re2 必須恰有一個全套 pytest 步驟：{re2_runs}"
    base_pytest, re2_pytest = base_steps[base_runs[0]], re2_steps[re2_runs[0]]
    assert base_pytest["run"].count(PYTEST_FULL) == 1 and re2_pytest["run"].count(PYTEST_FULL) == 1
    assert base_pytest["run"] == re2_pytest["run"], "兩個 job 的 pytest 命令列（含 --deselect）必須逐字相同"
    for name, step in (("pytest", base_pytest), ("pytest-re2", re2_pytest)):
        assert "if" not in step, f"{name} 的全套 pytest 步驟不得帶條件：{step.get('if')!r}"
    assert "env" not in base_pytest and "env" not in re2_pytest, "全套 pytest 步驟不得以 env 造成兩遍差異"

    # 3. re2：pytest 從頭到尾不裝，pytest-re2 在 pytest 前安裝。
    for step in base_steps:
        text = _step_text_without_name(step)
        if "regen_lock.py --check --base" in text:
            # L1 鎖步驟的 --allow-removal 清單是逐名核准的 nodeid，日後可能含 redos／re2 字樣：只掃命令本體與其餘欄位。
            text = text.split("--allow-removal")[0]
        assert not any(marker in text for marker in RE2_MARKERS), (
            f"pytest（無 re2）不得出現 re2／redos：{step.get('name', step.get('uses'))!r}"
        )
    assert not any(marker in json.dumps(base.get("env", {})) for marker in RE2_MARKERS), "pytest job env 不得含 re2"
    re2_installs = [
        i for i, step in enumerate(re2_steps)
        if "pip install" in str(step.get("run", "")) and "google-re2" in str(step.get("run", ""))
    ]
    assert len(re2_installs) == 1, f"pytest-re2 必須恰有一個安裝 google-re2 的步驟：{re2_installs}"
    assert re2_installs[0] < re2_runs[0], "pytest-re2 必須在跑 pytest 之前安裝 google-re2"
    assert "if" not in re2_steps[re2_installs[0]], "google-re2 安裝步驟不得帶條件"
    for index in range(re2_installs[0]):
        assert "google-re2" not in str(re2_steps[index].get("run", "")), "google-re2 只能由專屬步驟安裝"

    # 4. 證據索引檢查與兩個鎖檢查：只在 pytest、排在全套 pytest 之後、維持 !cancelled()。
    guards = {
        "L1 鎖": "regen_lock.py --check --base",
        "Stage 3 分母鎖": "tools.stage3.required_cases --check",
    }
    for label, needle in guards.items():
        in_base = [i for i, step in enumerate(base_steps) if needle in str(step.get("run", ""))]
        assert len(in_base) == 1, f"pytest 必須恰有一個{label}檢查步驟：{in_base}"
        assert in_base[0] > base_runs[0], f"{label}檢查必須排在全套 pytest 之後"
        _assert_runs_after_earlier_failure(base_steps[in_base[0]], f"tests.yml pytest（{label}）")
        assert "github.event_name == 'pull_request'" in str(base_steps[in_base[0]]["if"]), (
            f"{label}檢查仍只在 pull_request 事件執行（需要 PR base）"
        )
    for needle in (*guards.values(), "tools.stage3.evidence_index"):
        assert not any(needle in str(step.get("run", "")) for step in re2_steps), (
            f"pytest-re2 不得重複放 {needle!r}（鎖與證據索引檢查只留在 pytest）"
        )
    assert any("tools.stage3.evidence_index" in str(step.get("run", "")) for step in base_steps), (
        "Stage 3 證據索引逐提交檢查必須留在 pytest job"
    )

    # pytest 只允許這七步（依原順序）：checkout、setup-python、證據索引、測試相依、全套 pytest、L1 鎖、Stage 3 分母鎖；
    # 不得夾帶會改變測試環境或選集的額外步驟（與 pytest-re2 對稱）。
    base_checkout = next(s for s in base_steps if str(s.get("uses", "")).startswith("actions/checkout@"))
    base_setup = next(s for s in base_steps if str(s.get("uses", "")).startswith("actions/setup-python@"))
    base_evidence = next(s for s in base_steps if "tools.stage3.evidence_index" in str(s.get("run", "")))
    base_l1 = next(s for s in base_steps if "regen_lock.py --check --base" in str(s.get("run", "")))
    base_denominator = next(s for s in base_steps if "tools.stage3.required_cases --check" in str(s.get("run", "")))
    assert base_steps == [base_checkout, base_setup, base_evidence, base_deps, base_pytest, base_l1, base_denominator], (
        "pytest 的步驟必須恰為：checkout、setup-python、證據索引、測試相依、全套 pytest、L1 鎖、Stage 3 分母鎖"
    )

    # pytest-re2 只允許這五步（依序）：checkout、setup-python、測試相依、安裝 google-re2、全套 pytest；
    # 不得夾帶會改變測試環境或選集的額外步驟（刪檔、改 env、改 conftest…）。
    re2_checkout = next(s for s in re2_steps if str(s.get("uses", "")).startswith("actions/checkout@"))
    re2_setup = next(s for s in re2_steps if str(s.get("uses", "")).startswith("actions/setup-python@"))
    assert re2_steps == [re2_checkout, re2_setup, re2_deps, re2_steps[re2_installs[0]], re2_pytest], (
        "pytest-re2 的步驟必須恰為：checkout、setup-python、測試相依、安裝 google-re2、全套 pytest"
    )


def test_tests_workflow_pytest_split_into_parallel_jobs():
    """tests.yml 的無 re2／有 re2 兩遍已拆成平行的 pytest／pytest-re2 job，結構不變式見 `_assert_tests_pytest_split`。"""
    _assert_tests_pytest_split(_load_yaml(TESTS_YML))


def _mutate_re2_needs_pytest(doc):
    doc["jobs"]["pytest-re2"]["needs"] = "pytest"


def _mutate_pytest_needs_re2(doc):
    doc["jobs"]["pytest"]["needs"] = ["pytest-re2"]


def _mutate_drop_re2_job(doc):
    del doc["jobs"]["pytest-re2"]


def _mutate_re2_missing_labeled_guard(doc):
    del doc["jobs"]["pytest-re2"]["if"]


def _mutate_runner_differs(doc):
    doc["jobs"]["pytest-re2"]["runs-on"] = "ubuntu-latest"


def _mutate_re2_setup_python_differs(doc):
    step = next(s for s in doc["jobs"]["pytest-re2"]["steps"] if str(s.get("uses", "")).startswith("actions/setup-python@"))
    step["with"]["python-version"] = "3.12"


def _mutate_re2_deps_differ(doc):
    step = next(s for s in doc["jobs"]["pytest-re2"]["steps"] if "pip install" in str(s.get("run", "")))
    step["run"] = step["run"].replace("pyserial==3.5 ", "")


def _mutate_re2_command_drops_deselect(doc):
    step = doc["jobs"]["pytest-re2"]["steps"][_full_pytest_steps(doc["jobs"]["pytest-re2"])[0]]
    step["run"] = step["run"].replace(
        " --deselect tests/contract_blackbox/test_p7_invariants.py::test_release_during_login_waits_for_handle_close", "")


def _mutate_base_command_adds_flag(doc):
    step = doc["jobs"]["pytest"]["steps"][_full_pytest_steps(doc["jobs"]["pytest"])[0]]
    step["run"] += " -x"


def _mutate_re2_command_narrows_selection(doc):
    step = doc["jobs"]["pytest-re2"]["steps"][_full_pytest_steps(doc["jobs"]["pytest-re2"])[0]]
    step["run"] = step["run"].replace("python3 -m pytest -q tests/ ", "python3 -m pytest -q tests/test_wal.py ")


def _mutate_re2_pytest_step_conditional(doc):
    step = doc["jobs"]["pytest-re2"]["steps"][_full_pytest_steps(doc["jobs"]["pytest-re2"])[0]]
    step["if"] = "${{ github.event_name == 'pull_request' }}"


def _mutate_second_full_pass_back_in_pytest(doc):
    steps = doc["jobs"]["pytest"]["steps"]
    index = _full_pytest_steps(doc["jobs"]["pytest"])[0]
    steps.insert(index + 1, copy.deepcopy(steps[index]))


def _mutate_re2_install_inside_pytest(doc):
    steps = doc["jobs"]["pytest"]["steps"]
    index = _full_pytest_steps(doc["jobs"]["pytest"])[0]
    steps.insert(index, {"name": "安裝 google-re2", "run": "python3 -m pip install --disable-pip-version-check google-re2"})


def _mutate_re2_in_pytest_dependency_install(doc):
    step = next(s for s in doc["jobs"]["pytest"]["steps"] if "pip install" in str(s.get("run", "")))
    step["run"] += " google-re2"


def _mutate_redos_extra_in_pytest(doc):
    step = next(s for s in doc["jobs"]["pytest"]["steps"] if "pip install" in str(s.get("run", "")))
    step["run"] += " 'serialwrap[redos]'"


def _mutate_re2_installed_after_pytest(doc):
    steps = doc["jobs"]["pytest-re2"]["steps"]
    install = next(i for i, s in enumerate(steps) if "google-re2" in str(s.get("run", "")))
    steps.append(steps.pop(install))


def _mutate_re2_never_installed(doc):
    steps = doc["jobs"]["pytest-re2"]["steps"]
    steps.pop(next(i for i, s in enumerate(steps) if "google-re2" in str(s.get("run", ""))))


def _mutate_re2_installed_with_the_dependencies(doc):
    steps = doc["jobs"]["pytest-re2"]["steps"]
    install = next(i for i, s in enumerate(steps) if "google-re2" in str(s.get("run", "")))
    steps.pop(install)
    next(s for s in steps if "pip install" in str(s.get("run", "")))["run"] += " google-re2"


def _guard_step(doc, needle, job="pytest"):
    return next(s for s in doc["jobs"][job]["steps"] if needle in str(s.get("run", "")))


def _mutate_l1_lock_loses_cancelled(doc):
    _guard_step(doc, "regen_lock.py --check --base")["if"] = "${{ github.event_name == 'pull_request' }}"


def _mutate_denominator_lock_loses_cancelled(doc):
    _guard_step(doc, "tools.stage3.required_cases --check")["if"] = "${{ github.event_name == 'pull_request' }}"


def _mutate_l1_lock_uses_always(doc):
    _guard_step(doc, "regen_lock.py --check --base")["if"] = "${{ always() && github.event_name == 'pull_request' }}"


def _mutate_denominator_lock_loses_pull_request(doc):
    _guard_step(doc, "tools.stage3.required_cases --check")["if"] = "${{ !cancelled() }}"


def _mutate_l1_lock_before_pytest(doc):
    steps = doc["jobs"]["pytest"]["steps"]
    lock = steps.pop(next(i for i, s in enumerate(steps) if "regen_lock.py --check --base" in str(s.get("run", ""))))
    steps.insert(_full_pytest_steps(doc["jobs"]["pytest"])[0], lock)


def _mutate_denominator_lock_before_pytest(doc):
    steps = doc["jobs"]["pytest"]["steps"]
    lock = steps.pop(next(i for i, s in enumerate(steps) if "tools.stage3.required_cases --check" in str(s.get("run", ""))))
    steps.insert(_full_pytest_steps(doc["jobs"]["pytest"])[0], lock)


def _mutate_lock_moved_to_re2_job(doc):
    steps = doc["jobs"]["pytest"]["steps"]
    lock = steps.pop(next(i for i, s in enumerate(steps) if "regen_lock.py --check --base" in str(s.get("run", ""))))
    doc["jobs"]["pytest-re2"]["steps"].append(lock)


def _mutate_lock_duplicated_in_re2_job(doc):
    doc["jobs"]["pytest-re2"]["steps"].append(copy.deepcopy(_guard_step(doc, "tools.stage3.required_cases --check")))


def _mutate_evidence_index_duplicated_in_re2_job(doc):
    doc["jobs"]["pytest-re2"]["steps"].append(copy.deepcopy(_guard_step(doc, "tools.stage3.evidence_index")))


def _mutate_re2_job_env_changes_selection(doc):
    doc["jobs"]["pytest-re2"]["env"] = {"PYTEST_ADDOPTS": "-k not test_wal"}


def _mutate_re2_job_timeout_differs(doc):
    doc["jobs"]["pytest-re2"]["timeout-minutes"] = 30


def _mutate_re2_deps_step_conditional(doc):
    next(s for s in doc["jobs"]["pytest-re2"]["steps"] if "pip install" in str(s.get("run", "")) and "google-re2" not in str(s["run"]))["if"] = "false"


def _mutate_re2_extra_step_before_pytest(doc):
    steps = doc["jobs"]["pytest-re2"]["steps"]
    steps.insert(_full_pytest_steps(doc["jobs"]["pytest-re2"])[0], {"name": "清掉測試", "run": "rm -rf tests/contract_blackbox"})


def _mutate_pytest_extra_step_before_pytest(doc):
    steps = doc["jobs"]["pytest"]["steps"]
    steps.insert(_full_pytest_steps(doc["jobs"]["pytest"])[0], {"name": "清掉測試", "run": "rm -rf tests/contract_blackbox"})


def _mutate_pytest_extra_step_at_end(doc):
    doc["jobs"]["pytest"]["steps"].append({"name": "多餘步驟", "run": "echo done"})


def _mutate_pytest_steps_reordered(doc):
    steps = doc["jobs"]["pytest"]["steps"]
    steps.insert(2, steps.pop(3))  # 測試相依搬到證據索引之前


def _mutate_re2_in_both_dependency_installs(doc):
    for name in ("pytest", "pytest-re2"):
        next(s for s in doc["jobs"][name]["steps"] if "pip install" in str(s.get("run", "")))["run"] += " google-re2"


def _mutate_re2_install_hidden_in_lock_command(doc):
    step = _guard_step(doc, "regen_lock.py --check --base")
    step["run"] = step["run"].replace(
        "python3 tests/acceptance/regen_lock.py --check", "python3 -m pip install google-re2 && python3 tests/acceptance/regen_lock.py --check", 1)


def _mutate_job_continue_on_error(doc):
    doc["jobs"]["pytest-re2"]["continue-on-error"] = True


def _mutate_pytest_step_continue_on_error(doc):
    doc["jobs"]["pytest"]["steps"][_full_pytest_steps(doc["jobs"]["pytest"])[0]]["continue-on-error"] = True


def _mutate_re2_pytest_step_continue_on_error(doc):
    doc["jobs"]["pytest-re2"]["steps"][_full_pytest_steps(doc["jobs"]["pytest-re2"])[0]]["continue-on-error"] = "true"


def _mutate_lock_step_continue_on_error(doc):
    _guard_step(doc, "regen_lock.py --check --base")["continue-on-error"] = True


TESTS_SPLIT_MUTATIONS = [
    _mutate_re2_needs_pytest,
    _mutate_pytest_needs_re2,
    _mutate_drop_re2_job,
    _mutate_re2_missing_labeled_guard,
    _mutate_runner_differs,
    _mutate_re2_setup_python_differs,
    _mutate_re2_deps_differ,
    _mutate_re2_command_drops_deselect,
    _mutate_base_command_adds_flag,
    _mutate_re2_command_narrows_selection,
    _mutate_re2_pytest_step_conditional,
    _mutate_second_full_pass_back_in_pytest,
    _mutate_re2_install_inside_pytest,
    _mutate_re2_in_pytest_dependency_install,
    _mutate_redos_extra_in_pytest,
    _mutate_re2_installed_after_pytest,
    _mutate_re2_never_installed,
    _mutate_re2_installed_with_the_dependencies,
    _mutate_l1_lock_loses_cancelled,
    _mutate_denominator_lock_loses_cancelled,
    _mutate_l1_lock_uses_always,
    _mutate_denominator_lock_loses_pull_request,
    _mutate_l1_lock_before_pytest,
    _mutate_denominator_lock_before_pytest,
    _mutate_lock_moved_to_re2_job,
    _mutate_lock_duplicated_in_re2_job,
    _mutate_evidence_index_duplicated_in_re2_job,
    _mutate_pytest_extra_step_before_pytest,
    _mutate_pytest_extra_step_at_end,
    _mutate_pytest_steps_reordered,
    _mutate_re2_in_both_dependency_installs,
    _mutate_re2_install_hidden_in_lock_command,
    _mutate_re2_job_env_changes_selection,
    _mutate_re2_job_timeout_differs,
    _mutate_re2_deps_step_conditional,
    _mutate_re2_extra_step_before_pytest,
    _mutate_job_continue_on_error,
    _mutate_pytest_step_continue_on_error,
    _mutate_re2_pytest_step_continue_on_error,
    _mutate_lock_step_continue_on_error,
]


@pytest.mark.parametrize("mutation", TESTS_SPLIT_MUTATIONS, ids=lambda fn: fn.__name__.removeprefix("_mutate_"))
def test_tests_workflow_split_invariants_reject_mutation(mutation):
    """每條新不變式都先紅後綠：對真實 workflow 做對應破壞，`_assert_tests_pytest_split` 必須拒絕。"""
    original = _load_yaml(TESTS_YML)
    _assert_tests_pytest_split(original)  # 對照組：未破壞時通過
    mutated = copy.deepcopy(original)
    mutation(mutated)
    assert mutated != original, f"{mutation.__name__} 沒有實際改動 workflow，破壞無效"
    with pytest.raises(AssertionError):
        _assert_tests_pytest_split(mutated)


def test_tests_workflow_split_invariants_ignore_re2_words_in_allow_removal_list():
    """反向對照：L1 鎖 `--allow-removal` 的逐名核准清單日後可能含 redos／re2 的 nodeid，不得誤判成 pytest 安裝了 re2。"""
    doc = _load_yaml(TESTS_YML)
    step = _guard_step(doc, "regen_lock.py --check --base")
    step["run"] += "\n'p7_gate:x:linux:crates/sw-proto/tests/redos.rs::re2_linear_engine'\n"
    _assert_tests_pytest_split(doc)


# ---- release.yml 的 publish 測試 gate（擁有者 2026-12-13 裁決：比照 tests.yml 拆成兩個平行 job） ----
# 原本 publish 一個 job 內串兩遍整套 pytest 再 build／發布，同樣有 GitHub hosted 6 小時上限的風險。
RELEASE_TEST_JOBS = ("publish-pytest", "publish-pytest-re2")
# 發布鏈上的 job 共同的前置：policy check、tag 分類、RC 探測。
RELEASE_GATE_NEEDS = {"project-policy", "classify-tag", "find-rc-assets"}
# GitHub 的狀態函式不分大小寫；`needs.x.result == 'success'` 不是函式呼叫，不在此列。
STATUS_FUNCTION = re.compile(r"\b(?:always|cancelled|failure|success)\s*\(", re.IGNORECASE)
# 發布鏈的觸發條件釘成 literal（與拆分前的 publish 逐字相同）：只在 tag push、tag 為正式版、且無有效 RC 的回退路徑執行。
# 只比對子字串擋不住 `|| ...` 這類放寬：有效 RC 的正式 tag 會讓 legacy wheel 發布與 promote 同時執行（OD-104）。
RELEASE_PUBLISH_IF = (
    "${{ github.event_name == 'push' && needs.classify-tag.outputs.kind == 'release' "
    "&& needs.find-rc-assets.outputs.has_rc == 'false' }}"
)


def _needs(job: dict[str, Any]) -> set[str]:
    needs = job.get("needs", [])
    return {needs} if isinstance(needs, str) else set(needs)


def _single_full_pytest(job: dict[str, Any], where: str) -> dict[str, Any]:
    indexes = _full_pytest_steps(job)
    assert len(indexes) == 1, f"{where} 必須恰有一個全套 pytest 步驟：{indexes}"
    return job["steps"][indexes[0]]


def _first_step(steps: list[dict[str, Any]], predicate, where: str) -> dict[str, Any]:
    step = next((s for s in steps if predicate(s)), None)
    assert step is not None, f"{where} 缺少必要步驟"
    return step


def _assert_release_publish_split(release_doc: dict[str, Any], tests_doc: dict[str, Any]) -> None:
    """release.yml 的 publish 測試 gate 結構不變式（拆分前由 publish 同一 job 內兩遍保證）。

    1. publish-pytest／publish-pytest-re2 兩個 job 存在，彼此沒有 `needs`（平行、互不阻擋）；`needs` 精確等於
       發布鏈共同前置；publish 的 `needs` 為該前置加上兩個測試 job；下游 job 對 publish 的 `needs` 不變。
    2. 兩個測試 job 的 `if` 與 publish 逐字相同，且 publish 的 `if` 釘成原條件 literal（tag push／kind=release／has_rc=false，
       workflow_dispatch 補件路徑與 RC 都不觸發；下游 exe／Linux bundle 同一條件）；publish、兩個測試 job 與其下游 job 的 `if` 都不得出現狀態函式（保持隱含 success()，
       任一測試 job 失敗或被略過就不發布）。
    3. 兩個測試 job 的 job 層鍵集合、runner、權限逐字釘死；步驟序列釘死為
       publish-pytest＝checkout、setup-python、測試相依、pytest；publish-pytest-re2＝checkout、setup-python、測試相依、
       安裝 google-re2、pytest；不得夾帶改變測試環境或選集的額外步驟。
    4. 兩個 job 的 pytest 命令列（含全部 `--deselect`）與測試相依安裝、google-re2 安裝，逐字等於 tests.yml 對應 job
       （跨檔比對：兩邊同時被改成同一個錯誤也要被抓到）；每個步驟只允許 name／run，不得帶 `if`／`env`／`shell`。
    5. google-re2 只在 publish-pytest-re2 於 pytest 前安裝；publish-pytest 與 publish 從頭到尾不出現 re2／redos。
    6. publish 不再出現 pytest；其餘步驟維持：verify tag、安裝 build 相依、build wheel、建 Release、上傳。
    7. 發布鏈上沒有任何 job 或步驟設定 continue-on-error。
    """
    assert not {"env", "defaults"} & set(release_doc), (
        f"release.yml 頂層不得有 env／defaults（會讓兩個測試 job 的環境與 tests.yml 不同，例如 PYTEST_ADDOPTS）：{list(release_doc)}"
    )
    jobs = release_doc.get("jobs", {})
    for name in (*RELEASE_TEST_JOBS, "publish"):
        assert name in jobs, f"release.yml 缺少 {name} job（發布前的測試 gate 必須拆成兩個平行 job）"
    base, re2, publish = jobs["publish-pytest"], jobs["publish-pytest-re2"], jobs["publish"]
    base_steps, re2_steps = base["steps"], re2["steps"]
    test_jobs = (("publish-pytest", base), ("publish-pytest-re2", re2))

    # 1. needs：精確集合，兩個測試 job 互不等待，publish 等兩者，下游 job 對 publish 的 needs 不變。
    for name, job in test_jobs:
        assert _needs(job) == RELEASE_GATE_NEEDS, (
            f"{name} 的 needs 必須恰為 {sorted(RELEASE_GATE_NEEDS)}（兩個測試 job 必須平行、互不阻擋）：{job.get('needs')!r}"
        )
    assert _needs(publish) == RELEASE_GATE_NEEDS | set(RELEASE_TEST_JOBS), (
        f"publish 的 needs 必須恰為 {sorted(RELEASE_GATE_NEEDS)} 加上 publish-pytest 與 publish-pytest-re2（任一測試 job 失敗就不發布）：{publish.get('needs')!r}"
    )
    for name in ("publish-windows-exe", "publish-linux-bundle"):
        assert _needs(jobs[name]) == {"publish", "classify-tag", "find-rc-assets"}, (
            f"{name} 對 publish 的 needs 不得改變：{jobs[name].get('needs')!r}"
        )

    # 2. if：發布鏈上的 if 都不得有狀態函式；publish 釘成原條件 literal，兩個測試 job 與下游 job 的 if 與其逐字相同。
    # 先查狀態函式，錯誤訊息才會指出是 always()／!cancelled() 這類放行失敗測試的寫法；再釘 literal 擋其他放寬（如 `||`）。
    for name in ("publish", *RELEASE_TEST_JOBS, "publish-windows-exe", "publish-linux-bundle"):
        condition = str(jobs[name].get("if", ""))
        assert not STATUS_FUNCTION.search(condition), (
            f"{name} 的 if 不得使用狀態函式（always()／!cancelled() 等會讓測試 job 失敗時仍發布；須保持隱含 success()）：{condition!r}"
        )
    assert publish.get("if") == RELEASE_PUBLISH_IF, (
        f"publish 的 if 必須維持原條件（只在 tag push、正式版、無有效 RC 時執行；補件與 RC 路徑不得發布）：{publish.get('if')!r}"
    )
    for name, job in test_jobs:
        assert job.get("if") == publish.get("if"), f"{name} 的 if 必須與 publish 逐字相同：{job.get('if')!r} != {publish.get('if')!r}"
    for name in ("publish-windows-exe", "publish-linux-bundle"):
        assert jobs[name].get("if") == RELEASE_PUBLISH_IF, f"{name} 的 if 不得改變（與 publish 同一條件）：{jobs[name].get('if')!r}"

    # 3. job 層：鍵集合、runner、權限；步驟序列。
    for name, job in test_jobs:
        assert set(job) == {"if", "runs-on", "needs", "permissions", "steps"}, (
            f"{name} 的 job 層只允許 if／runs-on／needs／permissions／steps（不得以 env／timeout／strategy／continue-on-error 造成兩遍差異）：{sorted(job)}"
        )
        assert job["runs-on"] == "ubuntu-24.04", f"{name} 必須 runs-on: ubuntu-24.04：{job['runs-on']!r}"
        assert job["permissions"] == {"contents": "read"}, f"{name} 的權限必須只有 contents: read：{job['permissions']!r}"

    base_checkout = _first_step(base_steps, lambda s: str(s.get("uses", "")).startswith("actions/checkout@"), "publish-pytest checkout")
    base_setup = _first_step(base_steps, lambda s: str(s.get("uses", "")).startswith("actions/setup-python@"), "publish-pytest setup-python")
    assert set(base_checkout) == {"name", "uses", "with"} and base_checkout["with"] == {"fetch-depth": 0, "persist-credentials": False}, (
        f"checkout 必須完整歷史（fetch-depth: 0，架構證據綁定歷史 revision）且不保留憑證：{base_checkout!r}"
    )
    assert set(base_setup) == {"name", "uses", "with"} and base_setup["with"] == {"python-version": "3.12.3"}, (
        f"setup-python 必須釘 CPython 3.12.3：{base_setup!r}"
    )
    re2_checkout = _first_step(re2_steps, lambda s: str(s.get("uses", "")).startswith("actions/checkout@"), "publish-pytest-re2 checkout")
    re2_setup = _first_step(re2_steps, lambda s: str(s.get("uses", "")).startswith("actions/setup-python@"), "publish-pytest-re2 setup-python")
    assert _step_text_without_name(re2_checkout) == _step_text_without_name(base_checkout), (
        f"兩個測試 job 的 checkout 必須相同：{re2_checkout!r} != {base_checkout!r}"
    )
    assert _step_text_without_name(re2_setup) == _step_text_without_name(base_setup), (
        f"兩個測試 job 的 setup-python 必須相同：{re2_setup!r} != {base_setup!r}"
    )

    # （第 5 點先於逐字比對檢查，錯誤訊息才會指出 re2 位置不對）re2 只在 publish-pytest-re2：publish-pytest 與 publish 從頭到尾不出現 re2／redos（step name 不在此限）。
    for name, steps in (("publish-pytest", base_steps), ("publish", publish["steps"])):
        for step in steps:
            text = _step_text_without_name(step)
            assert not any(marker in text for marker in RE2_MARKERS), (
                f"{name} 不得出現 re2／redos：{step.get('name', step.get('uses'))!r}"
            )

    # tests.yml 的對照步驟（跨檔基準）。
    tests_jobs = tests_doc["jobs"]
    ref_base_pytest = _single_full_pytest(tests_jobs["pytest"], "tests.yml pytest")
    ref_re2_pytest = _single_full_pytest(tests_jobs["pytest-re2"], "tests.yml pytest-re2")
    ref_deps = _first_step(tests_jobs["pytest"]["steps"], lambda s: "pip install" in str(s.get("run", "")), "tests.yml pytest 測試相依")
    ref_re2_install = _first_step(
        tests_jobs["pytest-re2"]["steps"], lambda s: "google-re2" in str(s.get("run", "")), "tests.yml pytest-re2 google-re2 安裝"
    )

    base_deps = _first_step(base_steps, lambda s: "pip install" in str(s.get("run", "")), "publish-pytest 測試相依")
    re2_deps = _first_step(re2_steps, lambda s: "pip install" in str(s.get("run", "")), "publish-pytest-re2 測試相依")
    base_pytest = _single_full_pytest(base, "publish-pytest")
    re2_pytest = _single_full_pytest(re2, "publish-pytest-re2")
    re2_installs = [i for i, s in enumerate(re2_steps) if "google-re2" in str(s.get("run", ""))]
    assert len(re2_installs) == 1, f"publish-pytest-re2 必須恰有一個安裝 google-re2 的步驟：{re2_installs}"
    re2_install = re2_steps[re2_installs[0]]
    re2_pytest_index = _full_pytest_steps(re2)[0]
    assert re2_installs[0] < re2_pytest_index, "publish-pytest-re2 必須在跑 pytest 之前安裝 google-re2"

    # 4. 與 tests.yml 逐字相同；步驟只允許 name／run。
    for where, step, reference in (
        ("publish-pytest 測試相依", base_deps, ref_deps),
        ("publish-pytest-re2 測試相依", re2_deps, ref_deps),
        ("publish-pytest 的 pytest", base_pytest, ref_base_pytest),
        ("publish-pytest-re2 的 pytest", re2_pytest, ref_re2_pytest),
        ("publish-pytest-re2 的 google-re2 安裝", re2_install, ref_re2_install),
    ):
        assert step["run"] == reference["run"], f"{where} 必須與 tests.yml 對應步驟逐字相同：{step['run']!r} != {reference['run']!r}"
        assert set(step) == {"name", "run"}, f"{where} 只允許 name／run，不得帶 if／env／shell 等欄位：{sorted(step)}"
    assert base_pytest["run"] == re2_pytest["run"], "兩個測試 job 的 pytest 命令列（含 --deselect）必須逐字相同"
    assert base_pytest["run"].count(PYTEST_FULL) == 1 and re2_pytest["run"].count(PYTEST_FULL) == 1

    assert base_steps == [base_checkout, base_setup, base_deps, base_pytest], (
        "publish-pytest 的步驟必須恰為：checkout、setup-python、測試相依、全套 pytest"
    )
    assert re2_steps == [re2_checkout, re2_setup, re2_deps, re2_install, re2_pytest], (
        "publish-pytest-re2 的步驟必須恰為：checkout、setup-python、測試相依、安裝 google-re2、全套 pytest"
    )

    # 6. publish 不再跑 pytest；其餘步驟維持原順序。
    for step in publish["steps"]:
        assert "pytest" not in _step_text_without_name(step), (
            f"publish 不得再執行或安裝 pytest（測試已拆到 publish-pytest／publish-pytest-re2）：{step.get('name', step.get('uses'))!r}"
        )
    publish_order = [
        ("checkout", lambda s: str(s.get("uses", "")).startswith("actions/checkout@")),
        ("setup-python", lambda s: str(s.get("uses", "")).startswith("actions/setup-python@")),
        ("verify tag", lambda s: "does not match v" in str(s.get("run", ""))),
        ("安裝 build 相依", lambda s: "pip install" in str(s.get("run", ""))),
        ("build wheel", lambda s: "python3 -m build --wheel" in str(s.get("run", ""))),
        ("建 Release", lambda s: "gh release create" in str(s.get("run", ""))),
        ("上傳 wheel", lambda s: "gh release upload" in str(s.get("run", ""))),
    ]
    positions = []
    for label, predicate in publish_order:
        matches = [i for i, step in enumerate(publish["steps"]) if predicate(step)]
        assert len(matches) == 1, f"publish 必須恰有一個「{label}」步驟：{matches}"
        positions.append(matches[0])
    assert positions == sorted(positions), (
        f"publish 的步驟順序必須為：{[label for label, _ in publish_order]}：{positions}"
    )
    build_deps = publish["steps"][positions[3]]["run"].split()
    assert "build" in build_deps and "wheel" in build_deps, "publish 的 build 相依安裝必須含 build 與 wheel"

    # 7. 發布鏈上沒有 continue-on-error（job 層與步驟層）。
    for name in ("publish", *RELEASE_TEST_JOBS, "publish-windows-exe", "publish-linux-bundle"):
        assert "continue-on-error" not in jobs[name], f"{name} 不得設定 continue-on-error"
        for step in jobs[name]["steps"]:
            assert "continue-on-error" not in step, f"{name} 的步驟 {step.get('name', step.get('uses'))!r} 不得設定 continue-on-error"


def test_release_workflow_publish_tests_split_into_parallel_jobs():
    """release.yml 的 publish 已把無 re2／有 re2 兩遍 pytest 拆成平行的 publish-pytest／publish-pytest-re2 job，
    結構不變式見 `_assert_release_publish_split`。"""
    _assert_release_publish_split(_load_yaml(RELEASE_YML), _load_yaml(TESTS_YML))


def _rjob(doc, name):
    return doc["jobs"][name]


def _rstep_index(doc, job, needle):
    return next(i for i, step in enumerate(_rjob(doc, job)["steps"]) if needle in str(step.get("run", "")))


def _rpytest(doc, job):
    return _rjob(doc, job)["steps"][_rstep_index(doc, job, PYTEST_FULL)]


def _rmut_publish_if_always(doc):
    _rjob(doc, "publish")["if"] = _rjob(doc, "publish")["if"].replace("${{ ", "${{ always() && ", 1)


def _rmut_publish_if_not_cancelled(doc):
    _rjob(doc, "publish")["if"] = _rjob(doc, "publish")["if"].replace("${{ ", "${{ !cancelled() && ", 1)


def _rmut_publish_if_failure_or(doc):
    _rjob(doc, "publish")["if"] = _rjob(doc, "publish")["if"].replace("${{ ", "${{ failure() || ", 1)


def _rmut_all_three_ifs_always(doc):
    for name in ("publish", *RELEASE_TEST_JOBS):
        _rjob(doc, name)["if"] = _rjob(doc, name)["if"].replace("${{ ", "${{ always() && ", 1)


def _rmut_all_three_ifs_uppercase_status_function(doc):
    for name in ("publish", *RELEASE_TEST_JOBS):
        _rjob(doc, name)["if"] = _rjob(doc, name)["if"].replace("${{ ", "${{ Always() && ", 1)


def _rmut_test_job_if_always(doc):
    _rjob(doc, "publish-pytest-re2")["if"] = _rjob(doc, "publish-pytest-re2")["if"].replace("${{ ", "${{ !cancelled() && ", 1)


def _rmut_windows_exe_if_always(doc):
    _rjob(doc, "publish-windows-exe")["if"] = _rjob(doc, "publish-windows-exe")["if"].replace("${{ ", "${{ always() && ", 1)


def _rmut_linux_bundle_if_not_cancelled(doc):
    _rjob(doc, "publish-linux-bundle")["if"] = _rjob(doc, "publish-linux-bundle")["if"].replace("${{ ", "${{ !cancelled() && ", 1)


def _rmut_all_three_ifs_widened_with_or(doc):
    # 三者仍逐字相同、關鍵字仍在、也沒有狀態函式，但有效 RC 的正式 tag 會讓 legacy wheel 發布與 promote 同時執行（違反 OD-104）。
    for name in ("publish", *RELEASE_TEST_JOBS):
        condition = _rjob(doc, name)["if"]
        _rjob(doc, name)["if"] = condition.replace(" }}", " || needs.find-rc-assets.outputs.has_rc == 'true' }}", 1)


def _rmut_windows_exe_if_widened_with_or(doc):
    condition = _rjob(doc, "publish-windows-exe")["if"]
    _rjob(doc, "publish-windows-exe")["if"] = condition.replace(" }}", " || github.event_name == 'workflow_dispatch' }}", 1)


def _rmut_publish_needs_drops_pytest(doc):
    _rjob(doc, "publish")["needs"] = [n for n in _rjob(doc, "publish")["needs"] if n != "publish-pytest"]


def _rmut_publish_needs_drops_re2(doc):
    _rjob(doc, "publish")["needs"] = [n for n in _rjob(doc, "publish")["needs"] if n != "publish-pytest-re2"]


def _rmut_publish_needs_drops_both_test_jobs(doc):
    _rjob(doc, "publish")["needs"] = ["project-policy", "classify-tag", "find-rc-assets"]


def _rmut_publish_needs_drops_find_rc_assets(doc):
    _rjob(doc, "publish")["needs"] = [n for n in _rjob(doc, "publish")["needs"] if n != "find-rc-assets"]


def _rmut_drop_re2_job(doc):
    del doc["jobs"]["publish-pytest-re2"]
    _rjob(doc, "publish")["needs"] = [n for n in _rjob(doc, "publish")["needs"] if n != "publish-pytest-re2"]


def _rmut_drop_pytest_job(doc):
    del doc["jobs"]["publish-pytest"]
    _rjob(doc, "publish")["needs"] = [n for n in _rjob(doc, "publish")["needs"] if n != "publish-pytest"]


def _rmut_re2_needs_pytest(doc):
    _rjob(doc, "publish-pytest-re2")["needs"] = [*_rjob(doc, "publish-pytest-re2")["needs"], "publish-pytest"]


def _rmut_pytest_needs_re2(doc):
    _rjob(doc, "publish-pytest")["needs"] = [*_rjob(doc, "publish-pytest")["needs"], "publish-pytest-re2"]


def _rmut_test_job_needs_drops_find_rc_assets(doc):
    _rjob(doc, "publish-pytest")["needs"] = ["project-policy", "classify-tag"]


def _rmut_windows_exe_needs_drops_publish(doc):
    _rjob(doc, "publish-windows-exe")["needs"] = ["classify-tag", "find-rc-assets"]


def _rmut_linux_bundle_needs_drops_publish(doc):
    _rjob(doc, "publish-linux-bundle")["needs"] = ["classify-tag", "find-rc-assets"]


def _rmut_pytest_if_drops_push(doc):
    # workflow_dispatch 補件路徑會因此觸發測試 job。
    _rjob(doc, "publish-pytest")["if"] = _rjob(doc, "publish-pytest")["if"].replace("github.event_name == 'push' && ", "", 1)


def _rmut_re2_if_drops_has_rc(doc):
    _rjob(doc, "publish-pytest-re2")["if"] = _rjob(doc, "publish-pytest-re2")["if"].replace(
        " && needs.find-rc-assets.outputs.has_rc == 'false'", "", 1
    )


def _rmut_all_three_ifs_drop_push(doc):
    # 三者仍逐字相同，但 workflow_dispatch 補件路徑會重發 wheel：必須由「含 push」的斷言抓到。
    for name in ("publish", *RELEASE_TEST_JOBS):
        _rjob(doc, name)["if"] = _rjob(doc, name)["if"].replace("github.event_name == 'push' && ", "", 1)


def _rmut_re2_command_drops_deselect(doc):
    step = _rpytest(doc, "publish-pytest-re2")
    step["run"] = step["run"].replace(" --deselect tests/test_rust_bench_tools.py::test_cargo_workspace_tests_windows_native", "", 1)


def _rmut_pytest_command_adds_flag(doc):
    step = _rpytest(doc, "publish-pytest")
    step["run"] = step["run"].replace(PYTEST_FULL, PYTEST_FULL + " -x", 1)


def _rmut_both_commands_drop_same_deselect(doc):
    # 兩邊仍彼此相同；只有與 tests.yml 的跨檔比對抓得到。
    for name in RELEASE_TEST_JOBS:
        step = _rpytest(doc, name)
        step["run"] = step["run"].replace(
            " --deselect tests/test_rust_stage1b_registration.py::test_p4_required_cases_have_passing_evidence", "", 1
        )


def _rmut_both_commands_narrow_selection(doc):
    for name in RELEASE_TEST_JOBS:
        step = _rpytest(doc, name)
        step["run"] = step["run"].replace(PYTEST_FULL, "python3 -m pytest -q tests/test_release_workflow.py", 1)


def _rmut_pytest_command_swallows_failure(doc):
    step = _rpytest(doc, "publish-pytest")
    step["run"] += " || true"


def _rmut_pytest_step_conditional(doc):
    _rpytest(doc, "publish-pytest")["if"] = "${{ false }}"


def _rmut_re2_pytest_step_env(doc):
    _rpytest(doc, "publish-pytest-re2")["env"] = {"PYTHONHASHSEED": "0"}


def _rmut_pytest_step_continue_on_error(doc):
    _rpytest(doc, "publish-pytest")["continue-on-error"] = True


def _rmut_re2_pytest_step_continue_on_error(doc):
    _rpytest(doc, "publish-pytest-re2")["continue-on-error"] = "true"


def _rmut_test_job_continue_on_error(doc):
    _rjob(doc, "publish-pytest")["continue-on-error"] = True


def _rmut_publish_continue_on_error(doc):
    _rjob(doc, "publish")["continue-on-error"] = True


def _rmut_re2_install_moved_into_pytest_job(doc):
    base = _rjob(doc, "publish-pytest")
    install = copy.deepcopy(_rjob(doc, "publish-pytest-re2")["steps"][_rstep_index(doc, "publish-pytest-re2", "google-re2")])
    base["steps"].insert(_rstep_index(doc, "publish-pytest", PYTEST_FULL), install)


def _rmut_re2_in_pytest_dependency_install(doc):
    step = _rjob(doc, "publish-pytest")["steps"][_rstep_index(doc, "publish-pytest", "pip install")]
    step["run"] += " google-re2"


def _rmut_re2_in_both_dependency_installs(doc):
    for name in RELEASE_TEST_JOBS:
        step = _rjob(doc, name)["steps"][_rstep_index(doc, name, "pip install")]
        step["run"] += " google-re2"


def _rmut_re2_never_installed(doc):
    steps = _rjob(doc, "publish-pytest-re2")["steps"]
    del steps[_rstep_index(doc, "publish-pytest-re2", "google-re2")]


def _rmut_re2_installed_after_pytest(doc):
    steps = _rjob(doc, "publish-pytest-re2")["steps"]
    install = steps.pop(_rstep_index(doc, "publish-pytest-re2", "google-re2"))
    steps.append(install)


def _rmut_re2_installed_in_publish(doc):
    step = _rjob(doc, "publish")["steps"][_rstep_index(doc, "publish", "pip install")]
    step["run"] += " google-re2"


def _rmut_re2_install_prefixed_in_pytest_run(doc):
    step = _rpytest(doc, "publish-pytest")
    step["run"] = "python3 -m pip install google-re2 && " + step["run"]


def _rmut_publish_runs_pytest_again(doc):
    steps = _rjob(doc, "publish")["steps"]
    steps.insert(_rstep_index(doc, "publish", "python3 -m build --wheel"), {"name": "Run test suite", "run": _rpytest(doc, "publish-pytest")["run"]})


def _rmut_publish_installs_pytest(doc):
    step = _rjob(doc, "publish")["steps"][_rstep_index(doc, "publish", "pip install")]
    step["run"] += " pytest==9.0.3"


def _rmut_legacy_single_job_two_passes(doc):
    """拆分前的舊結構：兩個測試 job 不存在，publish 同一 job 內先裝相依、跑 pytest、再裝 re2 重跑。"""
    command = _rpytest(doc, "publish-pytest")["run"]
    deps = _rjob(doc, "publish-pytest")["steps"][_rstep_index(doc, "publish-pytest", "pip install")]["run"]
    for name in RELEASE_TEST_JOBS:
        del doc["jobs"][name]
    publish = _rjob(doc, "publish")
    publish["needs"] = ["project-policy", "classify-tag", "find-rc-assets"]
    at = _rstep_index(doc, "publish", "pip install")
    publish["steps"][at:at + 1] = [
        {"name": "Install test + build dependencies", "run": deps + " build"},
        {"name": "Run test suite (default install, no re2 -> fail-closed)", "run": command},
        {"name": "Install google-re2 and re-run (re2 linear engine)", "run": "python3 -m pip install google-re2\n" + command},
    ]


def _rmut_publish_build_before_verify(doc):
    steps = _rjob(doc, "publish")["steps"]
    build = steps.pop(_rstep_index(doc, "publish", "python3 -m build --wheel"))
    steps.insert(_rstep_index(doc, "publish", "does not match v"), build)


def _rmut_publish_drops_verify_tag(doc):
    steps = _rjob(doc, "publish")["steps"]
    del steps[_rstep_index(doc, "publish", "does not match v")]


def _rmut_publish_upload_before_create(doc):
    steps = _rjob(doc, "publish")["steps"]
    upload = steps.pop(_rstep_index(doc, "publish", "gh release upload"))
    steps.insert(_rstep_index(doc, "publish", "gh release create"), upload)


def _rmut_workflow_level_env_pytest_addopts(doc):
    # 兩個測試 job 同時被改變選集，彼此仍相同；只有「頂層不得有 env」與跨檔比對抓得到。
    doc["env"] = {"PYTEST_ADDOPTS": "-x"}


def _rmut_test_job_env(doc):
    _rjob(doc, "publish-pytest")["env"] = {"PYTHONHASHSEED": "0"}


def _rmut_test_job_timeout(doc):
    _rjob(doc, "publish-pytest-re2")["timeout-minutes"] = 340


def _rmut_runner_differs(doc):
    _rjob(doc, "publish-pytest")["runs-on"] = "ubuntu-latest"


def _rmut_test_job_permissions_write(doc):
    _rjob(doc, "publish-pytest-re2")["permissions"] = {"contents": "write"}


def _rmut_test_job_drops_permissions(doc):
    del _rjob(doc, "publish-pytest")["permissions"]


def _rmut_checkout_shallow(doc):
    step = _rjob(doc, "publish-pytest-re2")["steps"][0]
    del step["with"]["fetch-depth"]


def _rmut_checkout_persists_credentials(doc):
    _rjob(doc, "publish-pytest")["steps"][0]["with"]["persist-credentials"] = True


def _rmut_setup_python_differs(doc):
    _rjob(doc, "publish-pytest-re2")["steps"][1]["with"]["python-version"] = "3.12"


def _rmut_both_dependency_installs_drop_pyserial(doc):
    # 兩邊仍彼此相同；只有與 tests.yml 的跨檔比對抓得到。
    for name in RELEASE_TEST_JOBS:
        step = _rjob(doc, name)["steps"][_rstep_index(doc, name, "pip install")]
        step["run"] = step["run"].replace(" pyserial==3.5", "", 1)


def _rmut_re2_dependency_install_differs(doc):
    step = _rjob(doc, "publish-pytest-re2")["steps"][_rstep_index(doc, "publish-pytest-re2", "pip install")]
    step["run"] = step["run"].replace("jsonschema==4.10.3", "jsonschema==4.17.3", 1)


def _rmut_pytest_extra_step_before_pytest(doc):
    steps = _rjob(doc, "publish-pytest")["steps"]
    steps.insert(_rstep_index(doc, "publish-pytest", PYTEST_FULL), {"name": "Prune", "run": "rm -f tests/conftest.py"})


def _rmut_re2_extra_step_before_pytest(doc):
    steps = _rjob(doc, "publish-pytest-re2")["steps"]
    steps.insert(_rstep_index(doc, "publish-pytest-re2", PYTEST_FULL), {"name": "Prune", "run": "rm -f tests/conftest.py"})


def _rmut_pytest_extra_step_at_end(doc):
    _rjob(doc, "publish-pytest")["steps"].append({"name": "Extra", "run": "echo done"})


def _rmut_pytest_steps_reordered(doc):
    steps = _rjob(doc, "publish-pytest")["steps"]
    steps[1], steps[2] = steps[2], steps[1]


RELEASE_SPLIT_MUTATIONS = [
    _rmut_publish_if_always,
    _rmut_publish_if_not_cancelled,
    _rmut_publish_if_failure_or,
    _rmut_all_three_ifs_always,
    _rmut_all_three_ifs_uppercase_status_function,
    _rmut_test_job_if_always,
    _rmut_all_three_ifs_widened_with_or,
    _rmut_windows_exe_if_widened_with_or,
    _rmut_windows_exe_if_always,
    _rmut_linux_bundle_if_not_cancelled,
    _rmut_publish_needs_drops_pytest,
    _rmut_publish_needs_drops_re2,
    _rmut_publish_needs_drops_both_test_jobs,
    _rmut_publish_needs_drops_find_rc_assets,
    _rmut_drop_re2_job,
    _rmut_drop_pytest_job,
    _rmut_re2_needs_pytest,
    _rmut_pytest_needs_re2,
    _rmut_test_job_needs_drops_find_rc_assets,
    _rmut_windows_exe_needs_drops_publish,
    _rmut_linux_bundle_needs_drops_publish,
    _rmut_pytest_if_drops_push,
    _rmut_re2_if_drops_has_rc,
    _rmut_all_three_ifs_drop_push,
    _rmut_re2_command_drops_deselect,
    _rmut_pytest_command_adds_flag,
    _rmut_both_commands_drop_same_deselect,
    _rmut_both_commands_narrow_selection,
    _rmut_pytest_command_swallows_failure,
    _rmut_pytest_step_conditional,
    _rmut_re2_pytest_step_env,
    _rmut_pytest_step_continue_on_error,
    _rmut_re2_pytest_step_continue_on_error,
    _rmut_test_job_continue_on_error,
    _rmut_publish_continue_on_error,
    _rmut_re2_install_moved_into_pytest_job,
    _rmut_re2_in_pytest_dependency_install,
    _rmut_re2_in_both_dependency_installs,
    _rmut_re2_never_installed,
    _rmut_re2_installed_after_pytest,
    _rmut_re2_installed_in_publish,
    _rmut_re2_install_prefixed_in_pytest_run,
    _rmut_publish_runs_pytest_again,
    _rmut_publish_installs_pytest,
    _rmut_legacy_single_job_two_passes,
    _rmut_publish_build_before_verify,
    _rmut_publish_drops_verify_tag,
    _rmut_publish_upload_before_create,
    _rmut_workflow_level_env_pytest_addopts,
    _rmut_test_job_env,
    _rmut_test_job_timeout,
    _rmut_runner_differs,
    _rmut_test_job_permissions_write,
    _rmut_test_job_drops_permissions,
    _rmut_checkout_shallow,
    _rmut_checkout_persists_credentials,
    _rmut_setup_python_differs,
    _rmut_both_dependency_installs_drop_pyserial,
    _rmut_re2_dependency_install_differs,
    _rmut_pytest_extra_step_before_pytest,
    _rmut_re2_extra_step_before_pytest,
    _rmut_pytest_extra_step_at_end,
    _rmut_pytest_steps_reordered,
]


@pytest.mark.parametrize("mutation", RELEASE_SPLIT_MUTATIONS, ids=lambda fn: fn.__name__.removeprefix("_rmut_"))
def test_release_workflow_split_invariants_reject_mutation(mutation):
    """每條新不變式都先紅後綠：對真實 release.yml 做對應破壞，`_assert_release_publish_split` 必須拒絕。"""
    original = _load_yaml(RELEASE_YML)
    tests_doc = _load_yaml(TESTS_YML)
    _assert_release_publish_split(original, tests_doc)  # 對照組：未破壞時通過
    mutated = copy.deepcopy(original)
    mutation(mutated)
    assert mutated != original, f"{mutation.__name__} 沒有實際改動 workflow，破壞無效"
    with pytest.raises(AssertionError):
        _assert_release_publish_split(mutated, tests_doc)


def test_release_workflow_split_invariants_ignore_re2_and_pytest_words_in_step_names():
    """反向對照：step name 允許寫「no re2」「Run test suite」這類說明文字（真實 workflow 即如此），不得誤判成安裝了 re2。"""
    doc = _load_yaml(RELEASE_YML)
    for step in doc["jobs"]["publish-pytest"]["steps"] + doc["jobs"]["publish"]["steps"]:
        step["name"] = f"{step.get('name', 'step')}（no re2；redos；pytest）"
    _assert_release_publish_split(doc, _load_yaml(TESTS_YML))


def test_no_continue_on_error():
    """驗證 rust.yml 中任何 job 或 step 皆未設定 continue-on-error: true；
    tests.yml 的 pytest／pytest-re2 兩個平行 job 同樣不得以 continue-on-error 放行（逐項不變式見 `_assert_tests_pytest_split`）。"""
    tests_doc = _load_yaml(TESTS_YML)
    # 凍結鎖登記的 nodeid 不得變弱：原本在此斷言的「兩遍＋鎖檢查 !cancelled()」改由結構不變式一併檢查。
    _assert_tests_pytest_split(tests_doc)
    # release.yml 的 publish 測試 gate 同樣拆成兩個平行 job：發布鏈上的 job 與步驟都不得以 continue-on-error 放行。
    _assert_release_publish_split(_load_yaml(RELEASE_YML), tests_doc)
    for job_name in ("pytest", "pytest-re2"):
        job = tests_doc["jobs"][job_name]
        assert "continue-on-error" not in job, f"tests.yml 的 {job_name} job 不得設定 continue-on-error"
        assert all("continue-on-error" not in step for step in job["steps"]), (
            f"tests.yml 的 {job_name} job 的步驟不得設定 continue-on-error"
        )

    doc = _load_yaml(RUST_YML)
    jobs = doc.get("jobs", {})
    assert jobs, "rust.yml 缺少 jobs"

    for job_name, job_data in jobs.items():
        if not isinstance(job_data, dict):
            continue
        job_coe = job_data.get("continue-on-error")
        assert not (job_coe is True or str(job_coe).strip().lower() == "true"), (
            f"Job {job_name} 不得以 continue-on-error: true 放行"
        )
        for idx, step in enumerate(job_data.get("steps", [])):
            if not isinstance(step, dict):
                continue
            step_coe = step.get("continue-on-error")
            step_name = step.get("name", f"step-{idx}")
            assert not (step_coe is True or str(step_coe).strip().lower() == "true"), (
                f"Job {job_name} 的步驟 {step_name} 不得以 continue-on-error: true 放行"
            )


def test_tests_workflow_python_version():
    """驗證 tests.yml 的 pytest／pytest-re2 兩個 job 的 python-version 都釘為 '3.12.3'（§0.7 argparse 方言基準）。"""
    doc = _load_yaml(TESTS_YML)
    jobs = doc.get("jobs", {})
    for job_name in ("pytest", "pytest-re2"):
        assert job_name in jobs, f"tests.yml 缺少 {job_name!r} job"
        steps = jobs[job_name].get("steps", [])

        setup_python_steps = [
            step
            for step in steps
            if isinstance(step, dict) and "setup-python" in step.get("uses", "")
        ]
        assert setup_python_steps, f"tests.yml 的 {job_name} 缺少 setup-python 步驟"

        for step in setup_python_steps:
            py_ver = step.get("with", {}).get("python-version")
            assert py_ver == "3.12.3", (
                f"tests.yml 的 {job_name} python-version 必須釘為 '3.12.3'（目前為 {py_ver!r}）"
            )


def test_pytest_windows_provisions_pinned_cargo():
    """臨時 workspace 不會繼承 repo override，hosted job 必須明確指定工具鏈並強制 cargo。"""
    job = _load_yaml(TESTS_YML)["jobs"]["pytest-windows"]
    assert job["env"]["RUSTUP_TOOLCHAIN"] == "1.96.1"
    assert job["env"]["SW_REQUIRE_CARGO"] == "1"
    steps = job["steps"]
    rust_index = next(i for i, step in enumerate(steps) if step.get("uses", "").startswith("dtolnay/rust-toolchain@"))
    assert steps[rust_index]["uses"] == "dtolnay/rust-toolchain@1.96.1"
    assert steps[rust_index]["with"]["toolchain"] == "1.96.1"
    assert set(steps[rust_index]["with"]["targets"].split(",")) == {
        "x86_64-unknown-linux-gnu", "x86_64-pc-windows-gnu",
    }
    pytest_index = next(i for i, step in enumerate(steps) if "python -m pytest" in step.get("run", ""))
    assert rust_index < pytest_index


def test_pytest_windows_excludes_only_exit_driver_integrations():
    """hosted CI 不生產出口證據；排除名單不得含凍結 Windows 必要節點，出口 driver 仍跑完整集合。"""
    import json
    import shlex

    job = _load_yaml(TESTS_YML)["jobs"]["pytest-windows"]
    command = next(step["run"] for step in job["steps"] if "python -m pytest" in step.get("run", ""))
    tokens = shlex.split(command)
    excluded = [tokens[i + 1] for i, token in enumerate(tokens) if token == "--deselect"]
    assert set(excluded) == {
        "tests/test_rust_bench_tools.py::test_cargo_workspace_tests_windows_native",
        "tests/test_rust_bench_tools.py::test_ab_selection_follows_frozen_selector_per_platform",
        "tests/test_rust_stage1b_registration.py::test_p4_required_cases_have_passing_evidence",
    }
    lock = json.loads((REPO_ROOT / "tests/acceptance/l1_required.lock.json").read_text(encoding="utf-8"))
    for platforms in lock["sets"].values():
        assert not set(excluded).intersection(platforms.get("windows", {}).get("nodeids", []))
    driver = (REPO_ROOT / "scripts/rust/stage1_exit_driver.sh").read_text(encoding="utf-8")
    full_step = driver.split("step pytest_full_junit ", 1)[1].split("fresh_or_fail", 1)[0]
    assert "python3 -m pytest -q tests/" in full_step
    assert "--deselect" not in full_step


def test_golden_corpus_checkout_preserves_lf():
    """pyre oracle 拒絕 CRLF，Git 的 Windows 檢出必須保留原始 LF。"""
    attributes = (REPO_ROOT / ".gitattributes").read_text(encoding="utf-8")
    rules = [line.split() for line in attributes.splitlines() if line and not line.startswith("#")]
    assert ["scripts/rust/goldens/pyre_corpus.txt", "text", "eol=lf"] in rules
