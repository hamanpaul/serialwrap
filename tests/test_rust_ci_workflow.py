"""Rust CI workflow 與 Stage 1A 出口 gate 結構測試（P3-T19）。

以 PyYAML 解析 .github/workflows/rust.yml 與 .github/workflows/tests.yml，
驗證 CI workflow 結構、雙平台 job 定義、依序步驟、固定版本與安全限制（無 continue-on-error）。
tests.yml 的整套 pytest 分批平行、由同名 job 匯總（見 `_assert_tests_pytest_split`、`_assert_windows_pytest_split`）。
另以 .github/workflows/release.yml 驗證發布前的測試 gate 是相同的分批結構，且 publish 在任何一批失敗時不執行
（擁有者 2026-12-13 裁決，見 `_assert_release_publish_split`）。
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

# rust-linux 拆成 rust-linux-cargo 與 rust-linux-blackbox（分批），由 rust-linux 匯總；以下為各 job 中必須依序出現的命令字串。
RUST_LINUX_CARGO_COMMANDS = [
    "python3 scripts/rust/check_cfg_boundary.py",
    "python3 scripts/rust/check_dep_direction.py",
    "cargo check --workspace --all-targets",
    "source scripts/rust/gate_prereqs.sh --ci",
    # 命令不變，只把輸出另存一份；pipefail 必須先開，cargo 的結束碼才是步驟的結束碼。
    "set -o pipefail",
    "cargo test --workspace --all-features --no-fail-fast 2>&1 | tee target/ci-cargo/cargo-test.log",
    (
        "python3 scripts/ci/cargo_coverage.py --log target/ci-cargo/cargo-test.log "
        "--expect-ignored scripts/ci/cargo_ignored.json -- --workspace --all-features"
    ),
    "python3 scripts/rust/gen_error_codes.py --check",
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
    (
        "SERIALWRAP_CLI_EXE=$PWD/target/dev-bundle/bin/serialwrap "
        "python3 func-test/runner.py --mode pty --case sm-01-attach-to-ready"
    ),
]
# 和 cargo test --workspace 分開平行（issue 516）；兩者不共用建置結果，所以自己先建好 pytest 要用的執行檔。
RUST_LINUX_EXTRA_COMMANDS = [
    "cargo build --locked -p sw-daemon",
    "cargo build --locked -p sw-cli",
    # v053 R4：同一套 pyre_*、redos、golden 在 PikeVM 引擎下再跑一次（上一輪的 --all-features 是 lazy DFA）。
    "cargo test --locked -p sw-proto --features test-fakes --no-fail-fast 2>&1 | tee target/ci-cargo/cargo-test-pikevm.log",
    # V053-60e79db-2：session 收斂的 manager 窮舉另以放慢的 actor 跑一次（預設時序撞不到「actor 晚一步處理」的順序）。
    "SERIALWRAP_TEST_SETTLE_DELAY_MS=actor=10 cargo test --locked -p sw-core --features test-fakes --test v053_single_handle -- v053_convergence_manager_exhaustive",
    "SW_REQUIRE_CARGO=1 python3 -m pytest -q tests/test_rust_*.py",
]

RUST_LINUX_BLACKBOX_COMMANDS = [
    "/usr/bin/python3.12 -m venv target/ci-system-python",
    "mkdir -p /mnt/sw-tmp/pt",
    "scripts/rust/mkbundle.sh --release-bundle --stage 3 --profile release --out target/s24-bundle",
    "set -euo pipefail",
    "source scripts/rust/gate_prereqs.sh --ci",
    (
        "SW_RESOURCE_REPORT=$PWD/target/ci-blackbox/resource-report.json "
        "SERIALWRAP_CLI_EXE=\"$S24_BUNDLE_VERSION_ROOT/bin/serialwrap\" "
        "SERIALWRAP_DAEMON_EXE=\"$S24_BUNDLE_VERSION_ROOT/bin/serialwrapd\" "
        "SW_BUNDLE=\"$SW_BUNDLE\" SERIALWRAP_AB_LABEL=rust-linux "
        "python3 -m pytest -q tests/contract_blackbox "
        '-m "not windows_native and not windows_com" --deselect tests/contract_blackbox/test_cli_no_delegation.py '
        "--deselect tests/contract_blackbox/slice21/test_slice_scope.py::test_deferred_methods "
        "--confcutdir=tests/contract_blackbox -p no:cacheprovider --basetemp=/mnt/sw-tmp/pt/stage2 -o tmp_path_retention_policy=failed "
        "--junitxml=target/ci-blackbox/junit.xml "
        "-p scripts.ci.pytest_shard --ci-shard ${{ matrix.shard }}/${{ strategy.job-total }} "
        "--ci-shard-env rust-blackbox --ci-shard-out target/ci-blackbox"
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
    """驗證 rust-linux 的各執行 job 之 toolchain 釘為 1.96.1（含 Windows target 與 mingw）且 Python 釘為 3.12.3。"""
    jobs = _load_yaml(RUST_YML).get("jobs", {})
    assert "rust-linux" in jobs, "rust.yml 缺少 'rust-linux' job"
    for name in ("rust-linux-cargo", "rust-linux-extra", "rust-linux-blackbox"):
        assert name in jobs, f"rust.yml 缺少 {name!r} job"
        job = jobs[name]
        assert job.get("runs-on") == "ubuntu-24.04", f"{name} runs-on 必須為 ubuntu-24.04（setup-python 3.12.3）: {job.get('runs-on')}"
        assert job.get("steps"), f"{name} job 缺少 steps"

        job_str = yaml.dump(job)
        # toolchain 1.96.1
        assert "1.96.1" in job_str, f"{name} 必須安裝/指定 toolchain 1.96.1"
        assert "x86_64-pc-windows-gnu" in job_str, f"{name} 必須含 x86_64-pc-windows-gnu target"
        assert "gcc-mingw-w64-x86-64" in job_str, f"{name} 必須安裝 gcc-mingw-w64-x86-64"

        # Python 3.12.3
        assert "3.12.3" in job_str, f"{name} 必須指定 Python 3.12.3"
        assert "pyyaml" in job_str.lower(), f"{name} 必須安裝 PyYAML"
        assert "pytest" in job_str.lower(), f"{name} 必須安裝 pytest"
        assert "jsonschema" in job_str.lower(), f"{name} 必須安裝 jsonschema"


def _assert_ordered_commands(job: dict[str, Any], commands: list[str], where: str) -> None:
    """命令逐項出現在 job 的步驟中，且依序。"""
    step_runs = [step.get("run", "") for step in job.get("steps", []) if isinstance(step, dict) and "run" in step]
    current_step_idx = 0
    current_char_offset = 0
    for cmd in commands:
        # 逐項 in 斷言：命令必須出現在某個步驟中
        assert any(cmd in r for r in step_runs), f"命令 {cmd!r} 未在 {where} steps 中出現"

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
        assert found, f"命令 {cmd!r} 未在 {where} steps 中依序找到"


def _assert_rust_linux_split(doc: dict[str, Any]) -> None:
    """rust.yml 的 rust-linux-cargo／rust-linux-extra／rust-linux-blackbox → rust-linux 的結構不變式。

    1. 各執行 job 沒有 `needs`（平行）；rust-linux 是匯總，`always()` 讓任何一個失敗／取消時仍會執行並判失敗。
    2. 各執行 job 合起來含原本 rust-linux 的全部命令；cargo test 不拆、命令不變，事後核對每支恰好執行一次。
    3. 黑箱 harness 分批，批號連續、fail-fast 關閉，匯總核對的批數等於 matrix。
    4. 第一個檢查步驟之後的 run 步驟在前面步驟失敗時仍須執行（PR #278）；任何 job／步驟都沒有 continue-on-error。
    """
    jobs = doc.get("jobs", {})
    cargo, extra, blackbox, summary = (
        jobs["rust-linux-cargo"], jobs["rust-linux-extra"], jobs["rust-linux-blackbox"], jobs["rust-linux"]
    )
    common = {"if", "runs-on", "timeout-minutes", "concurrency", "env", "steps"}
    for name, job, keys in (
        ("rust-linux-cargo", cargo, common),
        ("rust-linux-extra", extra, common),
        ("rust-linux-blackbox", blackbox, common | {"strategy"}),
        ("rust-linux", summary, {"if", "needs", "runs-on", "steps"}),
    ):
        assert set(job) == keys, f"{name} 的 job 層只允許 {sorted(keys)}：{sorted(job)}"
        for step in job["steps"]:
            assert "continue-on-error" not in step, f"{name} 的步驟 {step.get('name', step.get('uses'))!r} 不得設定 continue-on-error"
    for name, job in (("rust-linux-cargo", cargo), ("rust-linux-extra", extra), ("rust-linux-blackbox", blackbox)):
        assert job["if"] == "github.event_name != 'schedule'", (name, job["if"])
        # 驗證 Windows target linker 注入
        assert job["env"] == {"CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER": "x86_64-w64-mingw32-gcc"}, (name, job["env"])

    _assert_ordered_commands(cargo, RUST_LINUX_CARGO_COMMANDS, "rust-linux-cargo")
    _assert_ordered_commands(extra, RUST_LINUX_EXTRA_COMMANDS, "rust-linux-extra")
    _assert_ordered_commands(blackbox, RUST_LINUX_BLACKBOX_COMMANDS, "rust-linux-blackbox")

    # 一輪露出全部（PR #278）：第一個檢查／準備步驟之後的每個 run 步驟，在前面步驟失敗時仍須執行。
    for name, job, needle, minimum in (
        ("rust-linux-cargo", cargo, "check_cfg_boundary.py", 11),
        ("rust-linux-extra", extra, "cargo build --locked", 3),
        ("rust-linux-blackbox", blackbox, "target/ci-system-python", 3),
    ):
        steps = job["steps"]
        first_check = next(i for i, step in enumerate(steps) if needle in str(step.get("run", "")))
        later_runs = [step for step in steps[first_check + 1:] if isinstance(step, dict) and "run" in step]
        assert len(later_runs) >= minimum, f"{name} 檢查步驟數量異常：{len(later_runs)}"
        for step in later_runs:
            _assert_runs_after_earlier_failure(step, name)
    cargo_tests = [step["run"] for step in cargo["steps"] if "cargo test --workspace" in str(step.get("run", ""))]
    assert len(cargo_tests) == 1 and "--no-fail-fast" in cargo_tests[0], "Linux cargo test 必須只跑一次並帶 --no-fail-fast（一個 test binary 紅時仍跑完其餘）"

    shards = _assert_matrix(blackbox, "rust-linux-blackbox")
    upload = next(step for step in blackbox["steps"] if str(step.get("with", {}).get("name", "")).startswith("rust-blackbox-shard-"))
    assert upload["if"] == NOT_CANCELLED and upload["with"] == {
        "name": "rust-blackbox-shard-${{ matrix.shard }}",
        "path": "target/ci-blackbox/shard.json\ntarget/ci-blackbox/junit.xml\n",
        "if-no-files-found": "error", "overwrite": True, "retention-days": 14,
    }, upload

    assert summary["if"] == "${{ always() && github.event_name != 'schedule' }}", summary["if"]
    assert summary["needs"] == ["rust-linux-cargo", "rust-linux-extra", "rust-linux-blackbox"] and summary["runs-on"] == "ubuntu-24.04"
    assert _nameless(summary["steps"])[2:] == [
        {"env": {"CARGO_RESULT": "${{ needs.rust-linux-cargo.result }}"}, "run": 'test "$CARGO_RESULT" = success'},
        {
            "if": NOT_CANCELLED, "env": {"EXTRA_RESULT": "${{ needs.rust-linux-extra.result }}"},
            "run": 'test "$EXTRA_RESULT" = success',
        },
        {
            "if": NOT_CANCELLED, "uses": "actions/download-artifact@v4",
            "with": {"pattern": "rust-blackbox-shard-*", "path": "${{ runner.temp }}/shards"},
        },
        {
            "if": NOT_CANCELLED,
            "env": {"SHARD_RESULT": "${{ needs.rust-linux-blackbox.result }}"},
            "run": (
                f'{VERIFY_TOOL} --env rust-blackbox --shards {shards} --needs-result "$SHARD_RESULT" '
                '--reports "$RUNNER_TEMP/shards" --expect-re2 absent '
                "--expect-excluded-file scripts/ci/blackbox_excluded.json --forbid-skips"
            ),
        },
    ], "rust-linux 匯總的步驟必須恰為：checkout、setup-python、核對 cargo 與 extra job 結果、下載報告、核對黑箱涵蓋"


def test_rust_linux_job_ordered_commands():
    """驗證 rust-linux 的執行 job 依序含指定命令字串，並由 rust-linux 匯總（不變式見 `_assert_rust_linux_split`）。"""
    _assert_rust_linux_split(_load_yaml(RUST_YML))

    # systemd stop 後須等 DUT PTY relay 排空停機前已送出的 TX，才能建立重啟前基線（黑箱步驟所跑測試的同步點）。
    _assert_supervision_restart_sync_points(
        (REPO_ROOT / "tests/contract_blackbox/test_s24_supervision_systemd.py").read_text(encoding="utf-8")
    )


def _rust_step(doc, job, needle):
    return next(step for step in doc["jobs"][job]["steps"] if needle in str(step.get("run", "")))


def _lmut_summary_not_always(doc):
    doc["jobs"]["rust-linux"]["if"] = "github.event_name != 'schedule'"


def _lmut_summary_drops_cargo_job(doc):
    doc["jobs"]["rust-linux"]["needs"].remove("rust-linux-cargo")


def _lmut_cargo_result_ignored(doc):
    doc["jobs"]["rust-linux"]["steps"].remove(_rust_step(doc, "rust-linux", "CARGO_RESULT"))


def _lmut_summary_drops_extra_job(doc):
    doc["jobs"]["rust-linux"]["needs"].remove("rust-linux-extra")


def _lmut_extra_result_ignored(doc):
    doc["jobs"]["rust-linux"]["steps"].remove(_rust_step(doc, "rust-linux", "EXTRA_RESULT"))


def _lmut_extra_pytest_removed(doc):
    doc["jobs"]["rust-linux-extra"]["steps"].remove(_rust_step(doc, "rust-linux-extra", "tests/test_rust_*.py"))


def _lmut_extra_slow_actor_removed(doc):
    doc["jobs"]["rust-linux-extra"]["steps"].remove(_rust_step(doc, "rust-linux-extra", "SETTLE_DELAY_MS"))


def _lmut_blackbox_result_ignored(doc):
    step = _rust_step(doc, "rust-linux", VERIFY_TOOL)
    step["run"] = step["run"].replace('--needs-result "$SHARD_RESULT" ', "")


def _lmut_matrix_and_count_differ(doc):
    doc["jobs"]["rust-linux-blackbox"]["strategy"]["matrix"]["shard"].pop()


def _lmut_blackbox_exclusions_unchecked(doc):
    step = _rust_step(doc, "rust-linux", VERIFY_TOOL)
    step["run"] = step["run"].replace(" --expect-excluded-file scripts/ci/blackbox_excluded.json", "")


def _lmut_blackbox_skips_allowed(doc):
    step = _rust_step(doc, "rust-linux", VERIFY_TOOL)
    step["run"] = step["run"].replace(" --forbid-skips", "")


def _lmut_cargo_ignored_unchecked(doc):
    step = _rust_step(doc, "rust-linux-cargo", "cargo_coverage.py")
    step["run"] = step["run"].replace("cargo_ignored.json", "other.json")


def _lmut_fail_fast(doc):
    doc["jobs"]["rust-linux-blackbox"]["strategy"]["fail-fast"] = True


def _lmut_summary_joins_concurrency(doc):
    doc["jobs"]["rust-linux"]["concurrency"] = copy.deepcopy(doc["jobs"]["rust-linux-cargo"]["concurrency"])


def _lmut_cargo_pipefail_dropped(doc):
    step = _rust_step(doc, "rust-linux-cargo", "cargo test --workspace")
    step["run"] = step["run"].replace("set -o pipefail\n", "")


def _lmut_cargo_selection_narrowed(doc):
    step = _rust_step(doc, "rust-linux-cargo", "cargo test --workspace")
    step["run"] = step["run"].replace("cargo test --workspace", "cargo test -p sw-core")


def _lmut_cargo_coverage_removed(doc):
    doc["jobs"]["rust-linux-cargo"]["steps"].remove(_rust_step(doc, "rust-linux-cargo", "cargo_coverage.py"))


def _lmut_blackbox_selection_narrowed(doc):
    step = _rust_step(doc, "rust-linux-blackbox", "scripts.ci.pytest_shard")
    step["run"] = step["run"].replace('-m "not windows_native and not windows_com"', '-m "core_portable or posix_only"')


def _lmut_blackbox_step_skipped_after_failure(doc):
    del _rust_step(doc, "rust-linux-blackbox", "scripts.ci.pytest_shard")["if"]


def _lmut_continue_on_error(doc):
    _rust_step(doc, "rust-linux-blackbox", "scripts.ci.pytest_shard")["continue-on-error"] = True


@pytest.mark.parametrize(
    "mutation",
    [
        _lmut_summary_not_always, _lmut_summary_drops_cargo_job, _lmut_cargo_result_ignored, _lmut_blackbox_result_ignored,
        _lmut_summary_drops_extra_job, _lmut_extra_result_ignored, _lmut_extra_pytest_removed, _lmut_extra_slow_actor_removed,
        _lmut_matrix_and_count_differ, _lmut_blackbox_exclusions_unchecked, _lmut_blackbox_skips_allowed,
        _lmut_cargo_ignored_unchecked, _lmut_fail_fast, _lmut_summary_joins_concurrency, _lmut_cargo_pipefail_dropped,
        _lmut_cargo_selection_narrowed, _lmut_cargo_coverage_removed, _lmut_blackbox_selection_narrowed,
        _lmut_blackbox_step_skipped_after_failure, _lmut_continue_on_error,
    ],
    ids=lambda fn: fn.__name__.removeprefix("_lmut_"),
)
def test_rust_linux_split_invariants_reject_mutation(mutation):
    original = _load_yaml(RUST_YML)
    _assert_rust_linux_split(original)
    mutated = copy.deepcopy(original)
    mutation(mutated)
    assert mutated != original, f"{mutation.__name__} 沒有實際改動 workflow，破壞無效"
    with pytest.raises(AssertionError):
        _assert_rust_linux_split(mutated)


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


# tests.yml 的 pytest 分批平行結構：無 re2 的整套由 pytest-shard 分批、pytest 匯總；re2 相關測試由 pytest-re2-shard 分批、
# pytest-re2 匯總；Windows 同樣分批＋匯總。
# 命令列釘成 literal：分批選項或 --deselect 任何一處被改動都要在這裡看得到。
PYTEST_FULL = "python3 -m pytest -q tests/"
RE2_MARKERS = ("re2", "redos")
LINUX_DESELECT = (
    "tests/test_rust_bench_tools.py::test_cargo_workspace_tests_windows_native",
    "tests/test_rust_stage1b_registration.py::test_p4_required_cases_have_passing_evidence",
    "tests/contract_blackbox/test_p7_invariants.py::test_release_during_login_waits_for_handle_close",
)
PYTEST_PREFIX = " ".join([PYTEST_FULL, *(f"--deselect {nodeid}" for nodeid in LINUX_DESELECT), "-p scripts.ci.pytest_shard"])
SHARD_OUTPUT = '--ci-shard-out "$RUNNER_TEMP/shard" --junitxml="$RUNNER_TEMP/shard/junit.xml"'
SHARD_COMMAND = f"{PYTEST_PREFIX} --ci-shard ${{{{ matrix.shard }}}}/${{{{ strategy.job-total }}}} --ci-shard-env linux {SHARD_OUTPUT}"
RE2_COMMAND = f"{PYTEST_PREFIX} --ci-shard ${{{{ matrix.shard }}}}/${{{{ strategy.job-total }}}} --ci-shard-env linux-re2 --ci-shard-scope re2 {SHARD_OUTPUT}"
# 部分黑箱測試需要 target/debug 的 Rust 執行檔；分批後不能依賴別批的測試順便建好。
# v053 R3：daemon 與 CLI 各自呼叫 cargo（合併建置會讓 CLI 帶上 lazy DFA）。
RUST_BUILD = "cargo build --locked -p sw-daemon\ncargo build --locked -p sw-cli"
VERIFY_TOOL = "python3 scripts/ci/shard_tests.py verify"
EXPECT_EXCLUDED = "--expect-excluded " + " ".join(LINUX_DESELECT)
# 匯總沿用原名 pytest-re2。
RE2_SHARD_JOB = "pytest-re2-shard"
NOT_LABELED = "github.event.action != 'labeled'"
NOT_CANCELLED = "${{ !cancelled() }}"


def _shard_verify(shards: int) -> str:
    return (
        f'{VERIFY_TOOL} --env linux --shards {shards} --needs-result "$SHARD_RESULT" --reports "$RUNNER_TEMP/shards" '
        f"--expect-re2 absent --check-re2-scope {EXPECT_EXCLUDED}"
    )


def _re2_verify(shards: int) -> str:
    return (
        f'{VERIFY_TOOL} --env linux-re2 --scope re2 --shards {shards} --needs-result "$SHARD_RESULT" --reports "$RUNNER_TEMP/shards" '
        f"--expect-re2 present {EXPECT_EXCLUDED}"
    )


def _full_pytest_steps(job: dict[str, Any]) -> list[int]:
    return [i for i, step in enumerate(job.get("steps", [])) if PYTEST_FULL in str(step.get("run", ""))]


def _step_text_without_name(step: dict[str, Any]) -> str:
    """步驟的可執行內容（run／env／with／uses／if），不含 name：name 允許寫「無 re2」這類說明文字。"""
    return json.dumps({k: v for k, v in step.items() if k != "name"}, ensure_ascii=False, sort_keys=True)


def _nameless(steps: list[dict[str, Any]]) -> list[dict[str, Any]]:
    return [{k: v for k, v in step.items() if k != "name"} for step in steps]


def _assert_matrix(job: dict[str, Any], where: str) -> int:
    """分批 matrix：批號必須是連續的 1～N（命令列以 matrix.shard/strategy.job-total 組成），且一批紅不得取消其他批。回傳 N。"""
    strategy = job.get("strategy")
    assert isinstance(strategy, dict) and set(strategy) == {"fail-fast", "matrix"}, f"{where} 的 strategy 只允許 fail-fast／matrix：{strategy!r}"
    assert strategy["fail-fast"] is False, f"{where} 必須 fail-fast: false（一批紅時其餘照跑，PR #278）"
    assert set(strategy["matrix"]) == {"shard"}, f"{where} 的 matrix 只允許 shard：{strategy['matrix']!r}"
    shards = strategy["matrix"]["shard"]
    assert isinstance(shards, list) and len(shards) >= 2 and shards == list(range(1, len(shards) + 1)), (
        f"{where} 的批號必須是連續的 1～N：{shards!r}"
    )
    return len(shards)


def _upload_step(platform: str) -> dict[str, Any]:
    return {
        "if": NOT_CANCELLED,
        "uses": "actions/upload-artifact@v4",
        "with": {
            "name": f"{platform}-shard-${{{{ matrix.shard }}}}", "path": "${{ runner.temp }}/shard",
            "if-no-files-found": "error", "overwrite": True, "retention-days": 14,
        },
    }


def _download_step(platform: str) -> dict[str, Any]:
    return {
        "uses": "actions/download-artifact@v4",
        "with": {"pattern": f"{platform}-shard-*", "path": "${{ runner.temp }}/shards"},
    }


def _assert_tests_pytest_split(doc: dict[str, Any]) -> None:
    """tests.yml 的 pytest-shard → pytest 與 pytest-re2-shard → pytest-re2 的結構不變式。

    1. 兩個分批 job 沒有 `needs`（平行、互不阻擋，PR #278「第一遍紅時第二遍仍跑」）；匯總各自只等自己的分批 job。
    2. pytest、pytest-re2 是匯總：`always()` 讓任何一批失敗／取消時仍會執行並判失敗；核對命令的批數等於 matrix 的批數，
       並以 `needs.<分批 job>.result` 判定；本身不執行測試。
    3. 命令列釘成 literal：兩個執行測試的 job 都收集整套 `tests/`、`--deselect` 相同，只差 `--ci-shard-scope re2`。
    4. google-re2 只在 pytest-re2-shard 於 pytest 前安裝；pytest-shard 從頭到尾不出現 re2／redos。
    5. 證據索引檢查與兩個鎖檢查只在 pytest、排在核對之後並維持 `!cancelled()`（PR #278）。
    6. job 層鍵集合與步驟序列釘死；任何 job／步驟都沒有 continue-on-error，執行測試的步驟不帶 `if`／`env`。
    """
    jobs = doc.get("jobs", {})
    names = ("pytest-shard", "pytest", RE2_SHARD_JOB, "pytest-re2")
    for name in names:
        assert name in jobs, f"tests.yml 缺少 {name} job"
    shard, summary, re2, re2_summary = (jobs[name] for name in names)
    assert not {"env", "defaults"} & set(doc), f"tests.yml 頂層不得有 env／defaults（例如 PYTEST_ADDOPTS 會改變選集）：{list(doc)}"

    # 1／6. job 層：鍵集合、needs、if、runner；沒有 continue-on-error。
    for name, job, keys in (
        # concurrency 的規則（只在 pull_request 取消同一 PR 的舊執行）由 tests/test_ci_concurrency.py 鎖住。
        ("pytest-shard", shard, {"if", "runs-on", "concurrency", "timeout-minutes", "strategy", "steps"}),
        ("pytest", summary, {"if", "needs", "runs-on", "steps"}),
        (RE2_SHARD_JOB, re2, {"if", "runs-on", "concurrency", "timeout-minutes", "strategy", "steps"}),
        ("pytest-re2", re2_summary, {"if", "needs", "runs-on", "steps"}),
    ):
        assert set(job) == keys, f"{name} 的 job 層只允許 {sorted(keys)}：{sorted(job)}"
        assert job["runs-on"] == "ubuntu-24.04", (name, job["runs-on"])
        for step in job["steps"]:
            assert "continue-on-error" not in step, f"{name} 的步驟 {step.get('name', step.get('uses'))!r} 不得設定 continue-on-error"
    assert summary["needs"] == ["pytest-shard"], f"pytest 必須只等 pytest-shard：{summary['needs']!r}"
    assert re2_summary["needs"] == [RE2_SHARD_JOB], f"pytest-re2 必須只等 {RE2_SHARD_JOB}：{re2_summary['needs']!r}"
    assert shard["if"] == re2["if"] == NOT_LABELED, (shard["if"], re2["if"])
    for name, job in (("pytest", summary), ("pytest-re2", re2_summary)):
        assert job["if"] == f"${{{{ always() && {NOT_LABELED} }}}}", (
            f"{name} 匯總必須以 always() 執行（否則一批失敗時變成「略過」）：{job['if']!r}"
        )
    shards = _assert_matrix(shard, "pytest-shard")
    re2_shards = _assert_matrix(re2, RE2_SHARD_JOB)

    # checkout、setup-python 四個 job 完全相同；測試相依在 pytest-re2 以外三個 job 完全相同。
    checkout, setup, deps = shard["steps"][:3]
    assert str(checkout.get("uses", "")).startswith("actions/checkout@") and checkout["with"] == {"fetch-depth": 0, "persist-credentials": False}
    assert str(setup.get("uses", "")).startswith("actions/setup-python@") and setup["with"] == {"python-version": "3.12.3"}
    assert set(deps) == {"name", "run"} and str(deps["run"]).startswith("python3 -m pip install "), deps
    assert not any(marker in deps["run"] for marker in RE2_MARKERS), "測試相依不得含 re2／redos（預設安裝路徑，#91）"

    # 3／4／6. 執行測試的 job：步驟序列與命令列釘死。
    assert _nameless(shard["steps"]) == _nameless([checkout, setup, deps, {"run": RUST_BUILD}, {"run": SHARD_COMMAND}, _upload_step("linux")]), (
        "pytest-shard 的步驟必須恰為：checkout、setup-python、測試相依、建置 Rust 執行檔、一批 pytest、上傳報告"
    )
    for step in shard["steps"]:
        assert not any(marker in _step_text_without_name(step) for marker in RE2_MARKERS), (
            f"pytest-shard（無 re2）不得出現 re2／redos：{step.get('name', step.get('uses'))!r}"
        )
    re2_install = {"run": "python3 -m pip install --disable-pip-version-check google-re2"}
    assert _nameless(re2["steps"]) == _nameless(
        [checkout, setup, deps, re2_install, {"run": RUST_BUILD}, {"run": RE2_COMMAND}, _upload_step("re2")]
    ), "pytest-re2-shard 的步驟必須恰為：checkout、setup-python、測試相依、安裝 google-re2、建置 Rust 執行檔、一批 re2 相關測試、上傳報告"

    # 2. re2 匯總：只下載各批報告並核對（報告名稱以 re2-shard- 開頭，不會被 pytest 匯總的 linux-shard-* 一起下載）。
    assert _nameless(re2_summary["steps"]) == _nameless([
        checkout, setup, {"if": NOT_CANCELLED, **_download_step("re2")},
        {"if": NOT_CANCELLED, "env": {"SHARD_RESULT": f"${{{{ needs.{RE2_SHARD_JOB}.result }}}}"}, "run": _re2_verify(re2_shards)},
    ]), "pytest-re2 的步驟必須恰為：checkout、setup-python、下載報告、核對（批數等於 matrix）"

    # 2／5. 匯總：不執行測試，依序為證據索引、測試相依（鎖檢查用）、下載、核對、兩個鎖檢查。
    assert not _full_pytest_steps(summary), "pytest 是匯總，不得執行測試"
    guards = {
        "證據索引": "tools.stage3.evidence_index",
        "L1 鎖": "regen_lock.py --check --base",
        "Stage 3 分母鎖": "tools.stage3.required_cases --check",
    }
    found = {}
    for label, needle in guards.items():
        matches = [step for step in summary["steps"] if needle in str(step.get("run", ""))]
        assert len(matches) == 1, f"pytest 必須恰有一個{label}檢查步驟：{len(matches)}"
        found[label] = matches[0]
        for name, job in (("pytest-shard", shard), (RE2_SHARD_JOB, re2), ("pytest-re2", re2_summary)):
            assert not any(needle in str(step.get("run", "")) for step in job["steps"]), f"{name} 不得重複放{label}檢查"
    for label in ("L1 鎖", "Stage 3 分母鎖"):
        _assert_runs_after_earlier_failure(found[label], f"tests.yml pytest（{label}）")
        assert "github.event_name == 'pull_request'" in str(found[label]["if"]), f"{label}檢查仍只在 pull_request 事件執行（需要 PR base）"
    lock_command = str(found["L1 鎖"]["run"]).split("--allow-removal")[0]
    assert "pip install" not in lock_command, "鎖檢查步驟不得夾帶安裝"
    verify = {
        "if": NOT_CANCELLED,
        "env": {"SHARD_RESULT": "${{ needs.pytest-shard.result }}"},
        "run": _shard_verify(shards),
    }
    assert _nameless(summary["steps"]) == _nameless([
        checkout, setup, found["證據索引"], deps, {"if": NOT_CANCELLED, **_download_step("linux")}, verify, found["L1 鎖"], found["Stage 3 分母鎖"],
    ]), "pytest 的步驟必須恰為：checkout、setup-python、證據索引、測試相依、下載報告、核對（批數等於 matrix）、L1 鎖、Stage 3 分母鎖"


def _assert_windows_pytest_split(doc: dict[str, Any]) -> None:
    """pytest-windows-shard → pytest-windows：分批、匯總與合併 artifact 的結構不變式。"""
    jobs = doc.get("jobs", {})
    shard, summary = jobs["pytest-windows-shard"], jobs["pytest-windows"]
    assert set(shard) == {"if", "runs-on", "concurrency", "timeout-minutes", "strategy", "env", "steps"}, sorted(shard)
    assert set(summary) == {"if", "needs", "runs-on", "steps"}, sorted(summary)
    assert shard["if"] == NOT_LABELED and shard["runs-on"] == "windows-latest"
    assert summary["if"] == f"${{{{ always() && {NOT_LABELED} }}}}" and summary["needs"] == ["pytest-windows-shard"]
    shards = _assert_matrix(shard, "pytest-windows-shard")
    for name, job in (("pytest-windows-shard", shard), ("pytest-windows", summary)):
        for step in job["steps"]:
            assert "continue-on-error" not in step, f"{name} 的步驟不得設定 continue-on-error"
    pytest_steps = [step for step in shard["steps"] if "python -m pytest" in str(step.get("run", ""))]
    assert len(pytest_steps) == 1 and "if" not in pytest_steps[0]
    command = " ".join(str(pytest_steps[0]["run"]).split())
    assert command.startswith('python -m pytest -q tests -m "core_portable or windows_native" --deselect ')
    assert command.endswith(
        "-p scripts.ci.pytest_shard --ci-shard ${{ matrix.shard }}/${{ strategy.job-total }} --ci-shard-env windows "
        '--ci-shard-out "${{ runner.temp }}/shard" --junitxml="${{ runner.temp }}/shard/junit.xml"'
    )
    assert pytest_steps[0]["env"] == {"SW_RESOURCE_REPORT": "${{ runner.temp }}/shard/resource-report-windows.json", "PYTHONUTF8": "1"}
    assert _nameless(shard["steps"])[-1] == _upload_step("windows")
    steps = _nameless(summary["steps"])
    assert not any("pytest -q" in str(step.get("run", "")) for step in steps), "pytest-windows 是匯總，不得執行測試"
    assert steps[2] == {"if": NOT_CANCELLED, **_download_step("windows")}
    assert steps[3] == {
        "if": NOT_CANCELLED,
        "env": {"SHARD_RESULT": "${{ needs.pytest-windows-shard.result }}"},
        "run": (
            f'{VERIFY_TOOL} --env windows --shards {shards} --needs-result "$SHARD_RESULT" --reports "$RUNNER_TEMP/shards" '
            "--expect-re2 absent --merged-junit junit-windows.xml --merged-resource-report resource-report-windows.json"
        ),
    }
    # 既有 artifact 的名稱與檔名不變。
    assert steps[4]["uses"] == "actions/upload-artifact@v4" and steps[4]["with"]["name"] == "l1-windows"
    assert steps[4]["with"]["path"].split() == ["resource-report-windows.json", "junit-windows.xml"]
    assert len(steps) == 5


def test_tests_workflow_pytest_split_into_parallel_jobs():
    """tests.yml 的整套 pytest 已分批平行，結構不變式見 `_assert_tests_pytest_split`、`_assert_windows_pytest_split`。"""
    doc = _load_yaml(TESTS_YML)
    _assert_tests_pytest_split(doc)
    _assert_windows_pytest_split(doc)


def _test_step(doc, job="pytest-shard"):
    return doc["jobs"][job]["steps"][_full_pytest_steps(doc["jobs"][job])[0]]


def _mutate_re2_needs_pytest(doc):
    doc["jobs"][RE2_SHARD_JOB]["needs"] = "pytest"


def _mutate_shard_needs_re2(doc):
    doc["jobs"]["pytest-shard"]["needs"] = ["pytest-re2"]


def _mutate_summary_needs_dropped(doc):
    del doc["jobs"]["pytest"]["needs"]


def _mutate_summary_skipped_when_a_shard_fails(doc):
    doc["jobs"]["pytest"]["if"] = NOT_LABELED


def _mutate_summary_not_cancelled_instead_of_always(doc):
    doc["jobs"]["pytest"]["if"] = f"${{{{ !cancelled() && {NOT_LABELED} }}}}"


def _mutate_drop_re2_job(doc):
    del doc["jobs"]["pytest-re2"]


def _mutate_drop_summary_job(doc):
    del doc["jobs"]["pytest"]


def _mutate_re2_missing_labeled_guard(doc):
    del doc["jobs"][RE2_SHARD_JOB]["if"]


def _mutate_runner_differs(doc):
    doc["jobs"][RE2_SHARD_JOB]["runs-on"] = "ubuntu-latest"


def _mutate_re2_setup_python_differs(doc):
    step = next(s for s in doc["jobs"][RE2_SHARD_JOB]["steps"] if str(s.get("uses", "")).startswith("actions/setup-python@"))
    step["with"]["python-version"] = "3.12"


def _mutate_re2_deps_differ(doc):
    step = next(s for s in doc["jobs"][RE2_SHARD_JOB]["steps"] if "pip install" in str(s.get("run", "")))
    step["run"] = step["run"].replace("pyserial==3.5 ", "")


def _mutate_matrix_shard_dropped(doc):
    doc["jobs"]["pytest-shard"]["strategy"]["matrix"]["shard"].pop()


def _mutate_matrix_shard_repeated(doc):
    doc["jobs"]["pytest-shard"]["strategy"]["matrix"]["shard"][-1] = 1


def _mutate_matrix_excludes_a_shard(doc):
    doc["jobs"]["pytest-shard"]["strategy"]["matrix"]["exclude"] = [{"shard": 2}]


def _mutate_fail_fast(doc):
    doc["jobs"]["pytest-shard"]["strategy"]["fail-fast"] = True


def _mutate_verify_expects_fewer_shards(doc):
    step = _guard_step(doc, VERIFY_TOOL)
    step["run"] = step["run"].replace(f"--shards {len(doc['jobs']['pytest-shard']['strategy']['matrix']['shard'])} ", "--shards 2 ")


def _mutate_verify_ignores_shard_result(doc):
    step = _guard_step(doc, VERIFY_TOOL)
    step["run"] = step["run"].replace('--needs-result "$SHARD_RESULT" ', "")


def _mutate_verify_reads_other_result(doc):
    _guard_step(doc, VERIFY_TOOL)["env"]["SHARD_RESULT"] = "success"


def _mutate_verify_drops_re2_scope_check(doc):
    step = _guard_step(doc, VERIFY_TOOL)
    step["run"] = step["run"].replace("--check-re2-scope ", "")


def _mutate_verify_removed(doc):
    doc["jobs"]["pytest"]["steps"].remove(_guard_step(doc, VERIFY_TOOL))


def _mutate_verify_swallows_failure(doc):
    _guard_step(doc, VERIFY_TOOL)["run"] += " || true"


def _mutate_re2_verify_removed(doc):
    doc["jobs"]["pytest-re2"]["steps"].remove(_guard_step(doc, VERIFY_TOOL, "pytest-re2"))


def _mutate_shard_rust_build_removed(doc):
    doc["jobs"]["pytest-shard"]["steps"].remove(_guard_step(doc, RUST_BUILD, "pytest-shard"))


def _mutate_shard_upload_removed(doc):
    doc["jobs"]["pytest-shard"]["steps"].pop()


def _mutate_shard_upload_shares_one_name(doc):
    doc["jobs"]["pytest-shard"]["steps"][-1]["with"]["name"] = "linux-shard"


def _mutate_re2_command_drops_deselect(doc):
    step = _test_step(doc, RE2_SHARD_JOB)
    step["run"] = step["run"].replace(f" --deselect {LINUX_DESELECT[2]}", "")


def _mutate_base_command_adds_flag(doc):
    _test_step(doc)["run"] += " -x"


def _mutate_base_command_narrows_selection(doc):
    step = _test_step(doc)
    step["run"] = step["run"].replace("python3 -m pytest -q tests/ ", "python3 -m pytest -q tests/ --ignore=tests/test_wal.py ")


def _mutate_base_scope_reduced_to_re2(doc):
    step = _test_step(doc)
    step["run"] = step["run"].replace("--ci-shard-env linux ", "--ci-shard-env linux --ci-shard-scope re2 ")


def _mutate_re2_command_narrows_selection(doc):
    step = _test_step(doc, RE2_SHARD_JOB)
    step["run"] = step["run"].replace("python3 -m pytest -q tests/ ", "python3 -m pytest -q tests/ -k matcher ")


def _mutate_re2_pytest_step_conditional(doc):
    _test_step(doc, RE2_SHARD_JOB)["if"] = "${{ github.event_name == 'pull_request' }}"


def _mutate_shard_pytest_step_conditional(doc):
    _test_step(doc)["if"] = "${{ matrix.shard != 3 }}"


def _mutate_full_pass_back_in_summary(doc):
    doc["jobs"]["pytest"]["steps"].insert(4, {"name": "整套", "run": PYTEST_FULL})


def _mutate_re2_install_inside_shard(doc):
    steps = doc["jobs"]["pytest-shard"]["steps"]
    steps.insert(3, {"name": "安裝 google-re2", "run": "python3 -m pip install --disable-pip-version-check google-re2"})


def _mutate_re2_in_shard_dependency_install(doc):
    step = next(s for s in doc["jobs"]["pytest-shard"]["steps"] if "pip install" in str(s.get("run", "")))
    step["run"] += " google-re2"


def _mutate_redos_extra_in_shard(doc):
    step = next(s for s in doc["jobs"]["pytest-shard"]["steps"] if "pip install" in str(s.get("run", "")))
    step["run"] += " 'serialwrap[redos]'"


def _mutate_re2_installed_after_pytest(doc):
    steps = doc["jobs"][RE2_SHARD_JOB]["steps"]
    install = next(i for i, s in enumerate(steps) if "google-re2" in str(s.get("run", "")))
    steps.append(steps.pop(install))


def _mutate_re2_never_installed(doc):
    steps = doc["jobs"][RE2_SHARD_JOB]["steps"]
    steps.pop(next(i for i, s in enumerate(steps) if "google-re2" in str(s.get("run", ""))))


def _mutate_re2_installed_with_the_dependencies(doc):
    steps = doc["jobs"][RE2_SHARD_JOB]["steps"]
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


def _move_before_verify(doc, needle):
    steps = doc["jobs"]["pytest"]["steps"]
    step = steps.pop(next(i for i, s in enumerate(steps) if needle in str(s.get("run", ""))))
    steps.insert(next(i for i, s in enumerate(steps) if VERIFY_TOOL in str(s.get("run", ""))), step)


def _mutate_l1_lock_before_verify(doc):
    _move_before_verify(doc, "regen_lock.py --check --base")


def _mutate_denominator_lock_before_verify(doc):
    _move_before_verify(doc, "tools.stage3.required_cases --check")


def _mutate_lock_moved_to_re2_job(doc):
    steps = doc["jobs"]["pytest"]["steps"]
    lock = steps.pop(next(i for i, s in enumerate(steps) if "regen_lock.py --check --base" in str(s.get("run", ""))))
    doc["jobs"]["pytest-re2"]["steps"].append(lock)


def _mutate_lock_duplicated_in_re2_job(doc):
    doc["jobs"]["pytest-re2"]["steps"].append(copy.deepcopy(_guard_step(doc, "tools.stage3.required_cases --check")))


def _mutate_evidence_index_duplicated_in_shard_job(doc):
    doc["jobs"]["pytest-shard"]["steps"].append(copy.deepcopy(_guard_step(doc, "tools.stage3.evidence_index")))


def _mutate_re2_job_env_changes_selection(doc):
    doc["jobs"][RE2_SHARD_JOB]["env"] = {"PYTEST_ADDOPTS": "-k not test_wal"}


def _mutate_workflow_env_changes_selection(doc):
    doc["env"] = {"PYTEST_ADDOPTS": "-k not test_wal"}


def _mutate_re2_deps_step_conditional(doc):
    next(s for s in doc["jobs"][RE2_SHARD_JOB]["steps"] if "pip install" in str(s.get("run", "")) and "google-re2" not in str(s["run"]))["if"] = "false"


def _mutate_re2_extra_step_before_pytest(doc):
    steps = doc["jobs"][RE2_SHARD_JOB]["steps"]
    steps.insert(_full_pytest_steps(doc["jobs"][RE2_SHARD_JOB])[0], {"name": "清掉測試", "run": "rm -rf tests/contract_blackbox"})


def _mutate_shard_extra_step_before_pytest(doc):
    steps = doc["jobs"]["pytest-shard"]["steps"]
    steps.insert(_full_pytest_steps(doc["jobs"]["pytest-shard"])[0], {"name": "清掉測試", "run": "rm -rf tests/contract_blackbox"})


def _mutate_pytest_extra_step_at_end(doc):
    doc["jobs"]["pytest"]["steps"].append({"name": "多餘步驟", "run": "echo done"})


def _mutate_pytest_steps_reordered(doc):
    steps = doc["jobs"]["pytest"]["steps"]
    steps.insert(2, steps.pop(3))  # 測試相依搬到證據索引之前


def _mutate_re2_in_both_dependency_installs(doc):
    for name in ("pytest-shard", "pytest", RE2_SHARD_JOB):
        next(s for s in doc["jobs"][name]["steps"] if "pip install" in str(s.get("run", "")))["run"] += " google-re2"


def _mutate_re2_install_hidden_in_lock_command(doc):
    step = _guard_step(doc, "regen_lock.py --check --base")
    step["run"] = step["run"].replace(
        "python3 tests/acceptance/regen_lock.py --check", "python3 -m pip install google-re2 && python3 tests/acceptance/regen_lock.py --check", 1)


def _mutate_job_continue_on_error(doc):
    doc["jobs"][RE2_SHARD_JOB]["continue-on-error"] = True


def _mutate_shard_job_continue_on_error(doc):
    doc["jobs"]["pytest-shard"]["continue-on-error"] = True


def _mutate_pytest_step_continue_on_error(doc):
    _test_step(doc)["continue-on-error"] = True


def _mutate_re2_pytest_step_continue_on_error(doc):
    _test_step(doc, RE2_SHARD_JOB)["continue-on-error"] = "true"


def _mutate_verify_step_continue_on_error(doc):
    _guard_step(doc, VERIFY_TOOL)["continue-on-error"] = True


def _mutate_lock_step_continue_on_error(doc):
    _guard_step(doc, "regen_lock.py --check --base")["continue-on-error"] = True


def _mutate_drop_re2_shard_job(doc):
    del doc["jobs"][RE2_SHARD_JOB]


def _mutate_re2_summary_needs_dropped(doc):
    del doc["jobs"]["pytest-re2"]["needs"]


def _mutate_re2_summary_skipped_when_a_shard_fails(doc):
    doc["jobs"]["pytest-re2"]["if"] = NOT_LABELED


def _mutate_re2_matrix_shard_dropped(doc):
    doc["jobs"][RE2_SHARD_JOB]["strategy"]["matrix"]["shard"].pop()


def _mutate_re2_matrix_shard_repeated(doc):
    doc["jobs"][RE2_SHARD_JOB]["strategy"]["matrix"]["shard"][-1] = 1


def _mutate_re2_matrix_and_verify_count_differ(doc):
    shards = doc["jobs"][RE2_SHARD_JOB]["strategy"]["matrix"]["shard"]
    shards.append(len(shards) + 1)


def _mutate_re2_fail_fast(doc):
    doc["jobs"][RE2_SHARD_JOB]["strategy"]["fail-fast"] = True


def _mutate_re2_every_shard_runs_the_first_part(doc):
    """各批都跑第 1 批：第 2 批的測試沒有任何人執行。"""
    step = _test_step(doc, RE2_SHARD_JOB)
    step["run"] = step["run"].replace("--ci-shard ${{ matrix.shard }}/", "--ci-shard 1/")


def _mutate_re2_scope_widened_in_verify(doc):
    step = _guard_step(doc, VERIFY_TOOL, "pytest-re2")
    step["run"] = step["run"].replace("--scope re2 ", "")


def _mutate_re2_verify_expects_one_shard(doc):
    step = _guard_step(doc, VERIFY_TOOL, "pytest-re2")
    step["run"] = step["run"].replace("--shards 2 ", "--shards 1 ")


def _mutate_re2_verify_ignores_shard_result(doc):
    step = _guard_step(doc, VERIFY_TOOL, "pytest-re2")
    step["run"] = step["run"].replace('--needs-result "$SHARD_RESULT" ', "")


def _mutate_re2_verify_reads_the_other_shards_result(doc):
    _guard_step(doc, VERIFY_TOOL, "pytest-re2")["env"]["SHARD_RESULT"] = "${{ needs.pytest-shard.result }}"


def _mutate_re2_verify_swallows_failure(doc):
    _guard_step(doc, VERIFY_TOOL, "pytest-re2")["run"] += " || true"


def _mutate_re2_verify_step_continue_on_error(doc):
    _guard_step(doc, VERIFY_TOOL, "pytest-re2")["continue-on-error"] = True


def _mutate_re2_upload_removed(doc):
    doc["jobs"][RE2_SHARD_JOB]["steps"].pop()


def _mutate_re2_upload_shares_one_name(doc):
    doc["jobs"][RE2_SHARD_JOB]["steps"][-1]["with"]["name"] = "re2-shard"


def _mutate_re2_upload_overwrites_the_base_reports(doc):
    doc["jobs"][RE2_SHARD_JOB]["steps"][-1]["with"]["name"] = "linux-shard-${{ matrix.shard }}"


def _mutate_re2_pass_back_in_re2_summary(doc):
    doc["jobs"]["pytest-re2"]["steps"].insert(2, copy.deepcopy(_test_step(doc, RE2_SHARD_JOB)))


TESTS_SPLIT_MUTATIONS = [
    _mutate_re2_needs_pytest,
    _mutate_shard_needs_re2,
    _mutate_summary_needs_dropped,
    _mutate_summary_skipped_when_a_shard_fails,
    _mutate_summary_not_cancelled_instead_of_always,
    _mutate_drop_re2_job,
    _mutate_drop_summary_job,
    _mutate_re2_missing_labeled_guard,
    _mutate_runner_differs,
    _mutate_re2_setup_python_differs,
    _mutate_re2_deps_differ,
    _mutate_matrix_shard_dropped,
    _mutate_matrix_shard_repeated,
    _mutate_matrix_excludes_a_shard,
    _mutate_fail_fast,
    _mutate_verify_expects_fewer_shards,
    _mutate_verify_ignores_shard_result,
    _mutate_verify_reads_other_result,
    _mutate_verify_drops_re2_scope_check,
    _mutate_verify_removed,
    _mutate_verify_swallows_failure,
    _mutate_re2_verify_removed,
    _mutate_shard_rust_build_removed,
    _mutate_shard_upload_removed,
    _mutate_shard_upload_shares_one_name,
    _mutate_re2_command_drops_deselect,
    _mutate_base_command_adds_flag,
    _mutate_base_command_narrows_selection,
    _mutate_base_scope_reduced_to_re2,
    _mutate_re2_command_narrows_selection,
    _mutate_re2_pytest_step_conditional,
    _mutate_shard_pytest_step_conditional,
    _mutate_full_pass_back_in_summary,
    _mutate_re2_install_inside_shard,
    _mutate_re2_in_shard_dependency_install,
    _mutate_redos_extra_in_shard,
    _mutate_re2_installed_after_pytest,
    _mutate_re2_never_installed,
    _mutate_re2_installed_with_the_dependencies,
    _mutate_l1_lock_loses_cancelled,
    _mutate_denominator_lock_loses_cancelled,
    _mutate_l1_lock_uses_always,
    _mutate_denominator_lock_loses_pull_request,
    _mutate_l1_lock_before_verify,
    _mutate_denominator_lock_before_verify,
    _mutate_lock_moved_to_re2_job,
    _mutate_lock_duplicated_in_re2_job,
    _mutate_evidence_index_duplicated_in_shard_job,
    _mutate_shard_extra_step_before_pytest,
    _mutate_pytest_extra_step_at_end,
    _mutate_pytest_steps_reordered,
    _mutate_re2_in_both_dependency_installs,
    _mutate_re2_install_hidden_in_lock_command,
    _mutate_re2_job_env_changes_selection,
    _mutate_workflow_env_changes_selection,
    _mutate_re2_deps_step_conditional,
    _mutate_re2_extra_step_before_pytest,
    _mutate_job_continue_on_error,
    _mutate_shard_job_continue_on_error,
    _mutate_pytest_step_continue_on_error,
    _mutate_re2_pytest_step_continue_on_error,
    _mutate_verify_step_continue_on_error,
    _mutate_lock_step_continue_on_error,
    _mutate_drop_re2_shard_job,
    _mutate_re2_summary_needs_dropped,
    _mutate_re2_summary_skipped_when_a_shard_fails,
    _mutate_re2_matrix_shard_dropped,
    _mutate_re2_matrix_shard_repeated,
    _mutate_re2_matrix_and_verify_count_differ,
    _mutate_re2_fail_fast,
    _mutate_re2_every_shard_runs_the_first_part,
    _mutate_re2_scope_widened_in_verify,
    _mutate_re2_verify_expects_one_shard,
    _mutate_re2_verify_ignores_shard_result,
    _mutate_re2_verify_reads_the_other_shards_result,
    _mutate_re2_verify_swallows_failure,
    _mutate_re2_verify_step_continue_on_error,
    _mutate_re2_upload_removed,
    _mutate_re2_upload_shares_one_name,
    _mutate_re2_upload_overwrites_the_base_reports,
    _mutate_re2_pass_back_in_re2_summary,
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


def _wmut_summary_not_always(doc):
    doc["jobs"]["pytest-windows"]["if"] = NOT_LABELED


def _wmut_matrix_and_count_differ(doc):
    doc["jobs"]["pytest-windows-shard"]["strategy"]["matrix"]["shard"].append(
        len(doc["jobs"]["pytest-windows-shard"]["strategy"]["matrix"]["shard"]) + 1)


def _wmut_marker_narrowed(doc):
    step = next(s for s in doc["jobs"]["pytest-windows-shard"]["steps"] if "python -m pytest" in str(s.get("run", "")))
    step["run"] = step["run"].replace("core_portable or windows_native", "windows_native")


def _wmut_result_not_checked(doc):
    step = _guard_step(doc, VERIFY_TOOL, "pytest-windows")
    step["run"] = step["run"].replace('--needs-result "$SHARD_RESULT" ', "")


def _wmut_artifact_renamed(doc):
    doc["jobs"]["pytest-windows"]["steps"][-1]["with"]["name"] = "l1-windows-merged"


@pytest.mark.parametrize(
    "mutation",
    [_wmut_summary_not_always, _wmut_matrix_and_count_differ, _wmut_marker_narrowed, _wmut_result_not_checked, _wmut_artifact_renamed],
    ids=lambda fn: fn.__name__.removeprefix("_wmut_"),
)
def test_windows_workflow_split_invariants_reject_mutation(mutation):
    original = _load_yaml(TESTS_YML)
    _assert_windows_pytest_split(original)
    mutated = copy.deepcopy(original)
    mutation(mutated)
    assert mutated != original, f"{mutation.__name__} 沒有實際改動 workflow，破壞無效"
    with pytest.raises(AssertionError):
        _assert_windows_pytest_split(mutated)


# ---- release.yml 的 publish 測試 gate（擁有者 2026-12-13 裁決拆成獨立 job；分批結構與 tests.yml 相同） ----
RELEASE_SHARD_JOB = "publish-pytest-shard"
RELEASE_RE2_SHARD_JOB = "publish-pytest-re2-shard"
# publish 直接等待的兩個測試 gate，各是自己那組分批的匯總。
RELEASE_TEST_JOBS = ("publish-pytest", "publish-pytest-re2")
# 實際執行 pytest 的 job。
RELEASE_RUN_JOBS = (RELEASE_SHARD_JOB, RELEASE_RE2_SHARD_JOB)
RELEASE_ALL_TEST_JOBS = (*RELEASE_RUN_JOBS, *RELEASE_TEST_JOBS)
# 發布鏈上的 job 共同的前置：policy check、tag 分類、RC 探測。
RELEASE_GATE_NEEDS = {"project-policy", "classify-tag", "find-rc-assets"}
# issue 473：內容已在 release PR 測過時，四個測試 job 的每一步都略過（job 仍成功）；job 層的 needs 與 if 不變。
REUSE_NOT_TRUE = "needs.classify-tag.outputs.reuse_tests != 'true'"
REUSE_STEP_IF = f"${{{{ {REUSE_NOT_TRUE} }}}}"
REUSE_UPLOAD_IF = f"${{{{ !cancelled() && {REUSE_NOT_TRUE} }}}}"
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


def _first_step(steps: list[dict[str, Any]], predicate, where: str) -> dict[str, Any]:
    step = next((s for s in steps if predicate(s)), None)
    assert step is not None, f"{where} 缺少必要步驟"
    return step


def _without_if(steps: list[dict[str, Any]]) -> list[dict[str, Any]]:
    return [{k: v for k, v in step.items() if k != "if"} for step in steps]


def _assert_same_steps_with_reuse_gate(steps: list[dict[str, Any]], reference: list[dict[str, Any]], where: str) -> None:
    """步驟除了略過條件外逐字相同；原本是 `!cancelled()` 的上傳步驟兩個條件都要有。"""
    assert _nameless(_without_if(steps)) == _nameless(_without_if(reference)), f"{where}（除了略過重跑的 if）"
    for step, ref in zip(steps, reference):
        assert ref.get("if") in (None, NOT_CANCELLED), f"對照步驟的 if 非預期：{ref.get('if')!r}"
        expected = REUSE_UPLOAD_IF if ref.get("if") == NOT_CANCELLED else REUSE_STEP_IF
        assert step.get("if") == expected, f"{where}：步驟 {step.get('name')!r} 的 if 必須是 {expected!r}：{step.get('if')!r}"


def _assert_reuse_decision(job: dict[str, Any]) -> None:
    """classify-tag 的判定步驟：權限只讀、只在推正式版 tag 時執行、輸出只取自該步驟；命令的行為由 test_release_test_reuse.py 實跑。"""
    assert set(job) == {"if", "runs-on", "permissions", "outputs", "steps"}, f"classify-tag 的 job 層欄位不符：{sorted(job)}"
    assert job["permissions"] == {"contents": "read", "actions": "read"}, (
        f"classify-tag 的權限必須只有 contents／actions 的 read：{job['permissions']!r}"
    )
    assert job["outputs"].get("reuse_tests") == "${{ steps.reuse-tests.outputs.reuse }}", (
        f"reuse_tests 必須取自判定步驟：{job['outputs'].get('reuse_tests')!r}"
    )
    decision = job["steps"][-1]
    assert set(decision) == {"name", "id", "if", "env", "run"}, f"classify-tag 的判定步驟欄位不符：{sorted(decision)}"
    assert (decision["id"], decision["if"], decision["env"]) == (
        "reuse-tests", "${{ github.event_name == 'push' && steps.classify.outputs.kind == 'release' }}", {"GH_TOKEN": "${{ github.token }}"},
    ), f"classify-tag 的判定步驟不符：{decision!r}"


def _assert_release_publish_split(release_doc: dict[str, Any], tests_doc: dict[str, Any]) -> None:
    """release.yml 的 publish 測試 gate 結構不變式。

    1. `needs`：publish-pytest-shard、publish-pytest-re2-shard 只等發布鏈共同前置（彼此平行）；publish-pytest、publish-pytest-re2
       另等各自的分批 job；publish 為前置加上 publish-pytest 與 publish-pytest-re2；下游 job 對 publish 的 `needs` 不變。
    2. 四個測試 job 的 `if` 與 publish 逐字相同，且 publish 的 `if` 釘成原條件 literal（tag push／kind=release／has_rc=false，
       workflow_dispatch 補件路徑與 RC 都不觸發；下游 exe／Linux bundle 同一條件）；這些 `if` 都不得出現狀態函式（保持隱含 success()，
       任何一批失敗、取消或被略過就不發布）。
    3. 測試 job 的 job 層鍵集合、runner、權限逐字釘死；步驟序列釘死，不得夾帶改變測試環境或選集的額外步驟。
    4. 批數、測試相依、google-re2 安裝、pytest 命令列（含全部 `--deselect`）、上傳／下載與核對命令，逐字等於 tests.yml 對應步驟
       （跨檔比對：兩邊同時被改成同一個錯誤也要被抓到）；執行測試的步驟只允許 name／run。
    5. google-re2 只在 publish-pytest-re2-shard 於 pytest 前安裝；publish-pytest-shard 與 publish 從頭到尾不出現 re2／redos。
    6. publish 不再出現 pytest；其餘步驟維持：verify tag、安裝 build 相依、build wheel、建 Release、上傳。
    7. 發布鏈上沒有任何 job 或步驟設定 continue-on-error。
    8. issue 473：四個測試 job 的每一步都帶略過條件（`reuse_tests != 'true'`），job 層不變，所以任何一批失敗仍擋住 publish。
    """
    assert not {"env", "defaults"} & set(release_doc), (
        f"release.yml 頂層不得有 env／defaults（會讓測試 job 的環境與 tests.yml 不同，例如 PYTEST_ADDOPTS）：{list(release_doc)}"
    )
    jobs = release_doc.get("jobs", {})
    for name in (*RELEASE_ALL_TEST_JOBS, "publish"):
        assert name in jobs, f"release.yml 缺少 {name} job"
    shard, re2, summary, re2_summary, publish = (jobs[name] for name in (*RELEASE_ALL_TEST_JOBS, "publish"))

    _assert_reuse_decision(jobs["classify-tag"])

    # 1. needs：精確集合。
    for name in RELEASE_RUN_JOBS:
        assert _needs(jobs[name]) == RELEASE_GATE_NEEDS, (
            f"{name} 的 needs 必須恰為 {sorted(RELEASE_GATE_NEEDS)}（執行測試的 job 必須平行、互不阻擋）：{jobs[name].get('needs')!r}"
        )
    assert _needs(summary) == RELEASE_GATE_NEEDS | {RELEASE_SHARD_JOB}, f"publish-pytest 必須等全部批次：{summary.get('needs')!r}"
    assert _needs(re2_summary) == RELEASE_GATE_NEEDS | {RELEASE_RE2_SHARD_JOB}, (
        f"publish-pytest-re2 必須等全部批次：{re2_summary.get('needs')!r}"
    )
    assert _needs(publish) == RELEASE_GATE_NEEDS | set(RELEASE_TEST_JOBS), (
        f"publish 的 needs 必須恰為 {sorted(RELEASE_GATE_NEEDS)} 加上 publish-pytest 與 publish-pytest-re2（任一測試 job 失敗就不發布）：{publish.get('needs')!r}"
    )
    for name in ("publish-windows-exe", "publish-linux-bundle"):
        assert _needs(jobs[name]) == {"publish", "classify-tag", "find-rc-assets"}, (
            f"{name} 對 publish 的 needs 不得改變：{jobs[name].get('needs')!r}"
        )

    # 2. if：發布鏈上的 if 都不得有狀態函式；publish 釘成原條件 literal，測試 job 與下游 job 的 if 與其逐字相同。
    # 先查狀態函式，錯誤訊息才會指出是 always()／!cancelled() 這類放行失敗測試的寫法；再釘 literal 擋其他放寬（如 `||`）。
    for name in ("publish", *RELEASE_ALL_TEST_JOBS, "publish-windows-exe", "publish-linux-bundle"):
        condition = str(jobs[name].get("if", ""))
        assert not STATUS_FUNCTION.search(condition), (
            f"{name} 的 if 不得使用狀態函式（always()／!cancelled() 等會讓測試 job 失敗時仍發布；須保持隱含 success()）：{condition!r}"
        )
    assert publish.get("if") == RELEASE_PUBLISH_IF, (
        f"publish 的 if 必須維持原條件（只在 tag push、正式版、無有效 RC 時執行；補件與 RC 路徑不得發布）：{publish.get('if')!r}"
    )
    for name in RELEASE_ALL_TEST_JOBS:
        assert jobs[name].get("if") == RELEASE_PUBLISH_IF, f"{name} 的 if 必須與 publish 逐字相同：{jobs[name].get('if')!r}"
    for name in ("publish-windows-exe", "publish-linux-bundle"):
        assert jobs[name].get("if") == RELEASE_PUBLISH_IF, f"{name} 的 if 不得改變（與 publish 同一條件）：{jobs[name].get('if')!r}"

    # 3. job 層：鍵集合、runner、權限、批數。
    common = {"if", "runs-on", "needs", "permissions", "steps"}
    for name, keys in (
        (RELEASE_SHARD_JOB, common | {"timeout-minutes", "strategy"}),
        (RELEASE_RE2_SHARD_JOB, common | {"timeout-minutes", "strategy"}),
        ("publish-pytest", common),
        ("publish-pytest-re2", common),
    ):
        job = jobs[name]
        assert set(job) == keys, f"{name} 的 job 層只允許 {sorted(keys)}（不得以 env／continue-on-error 等改變測試）：{sorted(job)}"
        assert job["runs-on"] == "ubuntu-24.04", f"{name} 必須 runs-on: ubuntu-24.04：{job['runs-on']!r}"
        assert job["permissions"] == {"contents": "read"}, f"{name} 的權限必須只有 contents: read：{job['permissions']!r}"
    tests_jobs = tests_doc["jobs"]
    for name, reference in ((RELEASE_SHARD_JOB, "pytest-shard"), (RELEASE_RE2_SHARD_JOB, RE2_SHARD_JOB)):
        _assert_matrix(jobs[name], name)
        assert jobs[name]["strategy"] == tests_jobs[reference]["strategy"], f"{name} 的分批必須與 tests.yml 的 {reference} 相同"
        assert jobs[name]["timeout-minutes"] == tests_jobs[reference]["timeout-minutes"], f"{name} 的 timeout-minutes 必須與 tests.yml 相同"

    # 5. re2 只在 publish-pytest-re2-shard（先於逐字比對檢查，錯誤訊息才會指出 re2 位置不對；step name 不在此限）。
    for name in (RELEASE_SHARD_JOB, "publish"):
        for step in jobs[name]["steps"]:
            assert not any(marker in _step_text_without_name(step) for marker in RE2_MARKERS), (
                f"{name} 不得出現 re2／redos：{step.get('name', step.get('uses'))!r}"
            )
    re2_installs = [i for i, s in enumerate(re2["steps"]) if "google-re2" in str(s.get("run", ""))]
    assert len(re2_installs) == 1, f"{RELEASE_RE2_SHARD_JOB} 必須恰有一個安裝 google-re2 的步驟：{re2_installs}"
    re2_pytests = _full_pytest_steps(re2)
    assert len(re2_pytests) == 1 and re2_installs[0] < re2_pytests[0], f"{RELEASE_RE2_SHARD_JOB} 必須在跑 pytest 之前安裝 google-re2"

    # 3／4. 步驟序列逐字等於 tests.yml 對應 job（name 可不同）；匯總去掉只屬於 PR 的證據索引、鎖檢查與其相依安裝。
    for name, reference in ((RELEASE_SHARD_JOB, "pytest-shard"), (RELEASE_RE2_SHARD_JOB, RE2_SHARD_JOB)):
        _assert_same_steps_with_reuse_gate(
            jobs[name]["steps"], tests_jobs[reference]["steps"], f"{name} 的步驟必須與 tests.yml 的 {reference} 逐字相同"
        )
    # 發布鏈以隱含 success() 前進：下載與核對步驟除了略過重跑的條件，不帶其他 if。
    for name, reference, shard_job, reports in (
        ("publish-pytest", "pytest", RELEASE_SHARD_JOB, "linux"), ("publish-pytest-re2", "pytest-re2", RELEASE_RE2_SHARD_JOB, "re2"),
    ):
        verify = _first_step(tests_jobs[reference]["steps"], lambda s: VERIFY_TOOL in str(s.get("run", "")), f"tests.yml {reference} 核對")
        _assert_same_steps_with_reuse_gate(jobs[name]["steps"], [
            *tests_jobs["pytest-shard"]["steps"][:2],
            _download_step(reports),
            {"env": {"SHARD_RESULT": f"${{{{ needs.{shard_job}.result }}}}"}, "run": verify["run"]},
        ], f"{name} 的步驟必須恰為：checkout、setup-python、下載報告、核對（命令與 tests.yml 逐字相同）")
    for name in RELEASE_RUN_JOBS:
        step = jobs[name]["steps"][_full_pytest_steps(jobs[name])[0]]
        assert set(step) == {"name", "if", "run"}, f"{name} 的 pytest 步驟只允許 name／if／run，不得帶 env／shell 等欄位：{sorted(step)}"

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
    for name in ("publish", *RELEASE_ALL_TEST_JOBS, "publish-windows-exe", "publish-linux-bundle"):
        assert "continue-on-error" not in jobs[name], f"{name} 不得設定 continue-on-error"
        for step in jobs[name]["steps"]:
            assert "continue-on-error" not in step, f"{name} 的步驟 {step.get('name', step.get('uses'))!r} 不得設定 continue-on-error"


def test_release_workflow_publish_tests_split_into_parallel_jobs():
    """release.yml 的 publish 測試 gate 與 tests.yml 相同地分批平行（publish-pytest-shard → publish-pytest、
    publish-pytest-re2-shard → publish-pytest-re2），    結構不變式見 `_assert_release_publish_split`。"""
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
    for name in ("publish", *RELEASE_ALL_TEST_JOBS):
        _rjob(doc, name)["if"] = _rjob(doc, name)["if"].replace("${{ ", "${{ always() && ", 1)


def _rmut_all_three_ifs_uppercase_status_function(doc):
    for name in ("publish", *RELEASE_ALL_TEST_JOBS):
        _rjob(doc, name)["if"] = _rjob(doc, name)["if"].replace("${{ ", "${{ Always() && ", 1)


def _rmut_test_job_if_always(doc):
    _rjob(doc, "publish-pytest-re2")["if"] = _rjob(doc, "publish-pytest-re2")["if"].replace("${{ ", "${{ !cancelled() && ", 1)


def _rmut_windows_exe_if_always(doc):
    _rjob(doc, "publish-windows-exe")["if"] = _rjob(doc, "publish-windows-exe")["if"].replace("${{ ", "${{ always() && ", 1)


def _rmut_linux_bundle_if_not_cancelled(doc):
    _rjob(doc, "publish-linux-bundle")["if"] = _rjob(doc, "publish-linux-bundle")["if"].replace("${{ ", "${{ !cancelled() && ", 1)


def _rmut_all_three_ifs_widened_with_or(doc):
    # 三者仍逐字相同、關鍵字仍在、也沒有狀態函式，但有效 RC 的正式 tag 會讓 legacy wheel 發布與 promote 同時執行（違反 OD-104）。
    for name in ("publish", *RELEASE_ALL_TEST_JOBS):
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
    _rjob(doc, RELEASE_RE2_SHARD_JOB)["needs"] = [*_rjob(doc, RELEASE_RE2_SHARD_JOB)["needs"], "publish-pytest"]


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
    for name in ("publish", *RELEASE_ALL_TEST_JOBS):
        _rjob(doc, name)["if"] = _rjob(doc, name)["if"].replace("github.event_name == 'push' && ", "", 1)


def _rmut_re2_command_drops_deselect(doc):
    step = _rpytest(doc, RELEASE_RE2_SHARD_JOB)
    step["run"] = step["run"].replace(" --deselect tests/test_rust_bench_tools.py::test_cargo_workspace_tests_windows_native", "", 1)


def _rmut_pytest_command_adds_flag(doc):
    step = _rpytest(doc, RELEASE_SHARD_JOB)
    step["run"] = step["run"].replace(PYTEST_FULL, PYTEST_FULL + " -x", 1)


def _rmut_both_commands_drop_same_deselect(doc):
    # 兩邊仍彼此相同；只有與 tests.yml 的跨檔比對抓得到。
    for name in RELEASE_RUN_JOBS:
        step = _rpytest(doc, name)
        step["run"] = step["run"].replace(
            " --deselect tests/test_rust_stage1b_registration.py::test_p4_required_cases_have_passing_evidence", "", 1
        )


def _rmut_both_commands_narrow_selection(doc):
    for name in RELEASE_RUN_JOBS:
        step = _rpytest(doc, name)
        step["run"] = step["run"].replace(PYTEST_FULL, "python3 -m pytest -q tests/test_release_workflow.py", 1)


def _rmut_pytest_command_swallows_failure(doc):
    step = _rpytest(doc, RELEASE_SHARD_JOB)
    step["run"] += " || true"


def _rmut_pytest_step_conditional(doc):
    _rpytest(doc, RELEASE_SHARD_JOB)["if"] = "${{ false }}"


def _rmut_re2_pytest_step_env(doc):
    _rpytest(doc, RELEASE_RE2_SHARD_JOB)["env"] = {"PYTHONHASHSEED": "0"}


def _rmut_pytest_step_continue_on_error(doc):
    _rpytest(doc, RELEASE_SHARD_JOB)["continue-on-error"] = True


def _rmut_re2_pytest_step_continue_on_error(doc):
    _rpytest(doc, RELEASE_RE2_SHARD_JOB)["continue-on-error"] = "true"


def _rmut_test_job_continue_on_error(doc):
    _rjob(doc, RELEASE_SHARD_JOB)["continue-on-error"] = True


def _rmut_publish_continue_on_error(doc):
    _rjob(doc, "publish")["continue-on-error"] = True


def _rmut_re2_install_moved_into_pytest_job(doc):
    base = _rjob(doc, RELEASE_SHARD_JOB)
    install = copy.deepcopy(_rjob(doc, RELEASE_RE2_SHARD_JOB)["steps"][_rstep_index(doc, RELEASE_RE2_SHARD_JOB, "google-re2")])
    base["steps"].insert(_rstep_index(doc, RELEASE_SHARD_JOB, PYTEST_FULL), install)


def _rmut_re2_in_pytest_dependency_install(doc):
    step = _rjob(doc, RELEASE_SHARD_JOB)["steps"][_rstep_index(doc, RELEASE_SHARD_JOB, "pip install")]
    step["run"] += " google-re2"


def _rmut_re2_in_both_dependency_installs(doc):
    for name in RELEASE_RUN_JOBS:
        step = _rjob(doc, name)["steps"][_rstep_index(doc, name, "pip install")]
        step["run"] += " google-re2"


def _rmut_re2_never_installed(doc):
    steps = _rjob(doc, RELEASE_RE2_SHARD_JOB)["steps"]
    del steps[_rstep_index(doc, RELEASE_RE2_SHARD_JOB, "google-re2")]


def _rmut_re2_installed_after_pytest(doc):
    steps = _rjob(doc, RELEASE_RE2_SHARD_JOB)["steps"]
    install = steps.pop(_rstep_index(doc, RELEASE_RE2_SHARD_JOB, "google-re2"))
    steps.append(install)


def _rmut_re2_installed_in_publish(doc):
    step = _rjob(doc, "publish")["steps"][_rstep_index(doc, "publish", "pip install")]
    step["run"] += " google-re2"


def _rmut_re2_install_prefixed_in_pytest_run(doc):
    step = _rpytest(doc, RELEASE_SHARD_JOB)
    step["run"] = "python3 -m pip install google-re2 && " + step["run"]


def _rmut_publish_runs_pytest_again(doc):
    steps = _rjob(doc, "publish")["steps"]
    steps.insert(_rstep_index(doc, "publish", "python3 -m build --wheel"), {"name": "Run test suite", "run": _rpytest(doc, RELEASE_SHARD_JOB)["run"]})


def _rmut_publish_installs_pytest(doc):
    step = _rjob(doc, "publish")["steps"][_rstep_index(doc, "publish", "pip install")]
    step["run"] += " pytest==9.0.3"


def _rmut_legacy_single_job_two_passes(doc):
    """拆分前的舊結構：兩個測試 job 不存在，publish 同一 job 內先裝相依、跑 pytest、再裝 re2 重跑。"""
    command = _rpytest(doc, RELEASE_SHARD_JOB)["run"]
    deps = _rjob(doc, RELEASE_SHARD_JOB)["steps"][_rstep_index(doc, RELEASE_SHARD_JOB, "pip install")]["run"]
    for name in RELEASE_ALL_TEST_JOBS:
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
    _rjob(doc, RELEASE_SHARD_JOB)["env"] = {"PYTHONHASHSEED": "0"}


def _rmut_test_job_timeout(doc):
    _rjob(doc, RELEASE_RE2_SHARD_JOB)["timeout-minutes"] = 340


def _rmut_runner_differs(doc):
    _rjob(doc, RELEASE_SHARD_JOB)["runs-on"] = "ubuntu-latest"


def _rmut_test_job_permissions_write(doc):
    _rjob(doc, RELEASE_RE2_SHARD_JOB)["permissions"] = {"contents": "write"}


def _rmut_test_job_drops_permissions(doc):
    del _rjob(doc, RELEASE_SHARD_JOB)["permissions"]


def _rmut_checkout_shallow(doc):
    step = _rjob(doc, RELEASE_RE2_SHARD_JOB)["steps"][0]
    del step["with"]["fetch-depth"]


def _rmut_checkout_persists_credentials(doc):
    _rjob(doc, RELEASE_SHARD_JOB)["steps"][0]["with"]["persist-credentials"] = True


def _rmut_setup_python_differs(doc):
    _rjob(doc, RELEASE_RE2_SHARD_JOB)["steps"][1]["with"]["python-version"] = "3.12"


def _rmut_both_dependency_installs_drop_pyserial(doc):
    # 兩邊仍彼此相同；只有與 tests.yml 的跨檔比對抓得到。
    for name in RELEASE_RUN_JOBS:
        step = _rjob(doc, name)["steps"][_rstep_index(doc, name, "pip install")]
        step["run"] = step["run"].replace(" pyserial==3.5", "", 1)


def _rmut_re2_dependency_install_differs(doc):
    step = _rjob(doc, RELEASE_RE2_SHARD_JOB)["steps"][_rstep_index(doc, RELEASE_RE2_SHARD_JOB, "pip install")]
    step["run"] = step["run"].replace("jsonschema==4.10.3", "jsonschema==4.17.3", 1)


def _rmut_pytest_extra_step_before_pytest(doc):
    steps = _rjob(doc, RELEASE_SHARD_JOB)["steps"]
    steps.insert(_rstep_index(doc, RELEASE_SHARD_JOB, PYTEST_FULL), {"name": "Prune", "run": "rm -f tests/conftest.py"})


def _rmut_re2_extra_step_before_pytest(doc):
    steps = _rjob(doc, RELEASE_RE2_SHARD_JOB)["steps"]
    steps.insert(_rstep_index(doc, RELEASE_RE2_SHARD_JOB, PYTEST_FULL), {"name": "Prune", "run": "rm -f tests/conftest.py"})


def _rmut_pytest_extra_step_at_end(doc):
    _rjob(doc, RELEASE_SHARD_JOB)["steps"].append({"name": "Extra", "run": "echo done"})


def _rmut_pytest_steps_reordered(doc):
    steps = _rjob(doc, RELEASE_SHARD_JOB)["steps"]
    steps[1], steps[2] = steps[2], steps[1]


def _rmut_summary_does_not_wait_for_shards(doc):
    _rjob(doc, "publish-pytest")["needs"].remove(RELEASE_SHARD_JOB)


def _rmut_shard_job_dropped(doc):
    del doc["jobs"][RELEASE_SHARD_JOB]
    _rjob(doc, "publish-pytest")["needs"].remove(RELEASE_SHARD_JOB)


def _rmut_shard_matrix_differs_from_tests(doc):
    _rjob(doc, RELEASE_SHARD_JOB)["strategy"]["matrix"]["shard"].pop()


def _rmut_shard_fail_fast(doc):
    _rjob(doc, RELEASE_SHARD_JOB)["strategy"]["fail-fast"] = True


def _rmut_summary_verify_removed(doc):
    _rjob(doc, "publish-pytest")["steps"].pop()


def _rmut_summary_verify_ignores_result(doc):
    _rjob(doc, "publish-pytest")["steps"][-1]["env"]["SHARD_RESULT"] = "success"


def _rmut_summary_verify_command_differs(doc):
    step = _rjob(doc, "publish-pytest")["steps"][-1]
    step["run"] = step["run"].replace("--expect-re2 absent ", "--expect-re2 present ", 1)


def _rmut_summary_verify_swallows_failure(doc):
    _rjob(doc, "publish-pytest")["steps"][-1]["continue-on-error"] = True


def _rmut_re2_verify_removed(doc):
    _rjob(doc, "publish-pytest-re2")["steps"].pop()


def _rmut_re2_scope_differs_from_tests(doc):
    step = _rpytest(doc, RELEASE_RE2_SHARD_JOB)
    step["run"] = step["run"].replace("--ci-shard-scope re2", "--ci-shard-scope all", 1)


def _rmut_re2_summary_does_not_wait_for_shards(doc):
    _rjob(doc, "publish-pytest-re2")["needs"].remove(RELEASE_RE2_SHARD_JOB)


def _rmut_re2_shard_job_dropped(doc):
    del doc["jobs"][RELEASE_RE2_SHARD_JOB]
    _rjob(doc, "publish-pytest-re2")["needs"].remove(RELEASE_RE2_SHARD_JOB)


def _rmut_re2_shard_matrix_differs_from_tests(doc):
    _rjob(doc, RELEASE_RE2_SHARD_JOB)["strategy"]["matrix"]["shard"].append(3)


def _rmut_re2_shard_fail_fast(doc):
    _rjob(doc, RELEASE_RE2_SHARD_JOB)["strategy"]["fail-fast"] = True


def _rmut_re2_shard_if_always(doc):
    _rjob(doc, RELEASE_RE2_SHARD_JOB)["if"] = _rjob(doc, RELEASE_RE2_SHARD_JOB)["if"].replace("${{ ", "${{ always() && ", 1)


def _rmut_re2_verify_ignores_result(doc):
    _rjob(doc, "publish-pytest-re2")["steps"][-1]["env"]["SHARD_RESULT"] = "success"


def _rmut_re2_verify_command_differs(doc):
    step = _rjob(doc, "publish-pytest-re2")["steps"][-1]
    step["run"] = step["run"].replace("--shards 2 ", "--shards 1 ", 1)


def _rmut_re2_verify_swallows_failure(doc):
    _rjob(doc, "publish-pytest-re2")["steps"][-1]["continue-on-error"] = True


def _rmut_publish_waits_for_re2_shards_only(doc):
    """publish 直接等各批、略過匯總：漏跑或重複就沒有人核對。"""
    needs = _rjob(doc, "publish")["needs"]
    needs[needs.index("publish-pytest-re2")] = RELEASE_RE2_SHARD_JOB


RELEASE_SPLIT_MUTATIONS = [
    _rmut_summary_does_not_wait_for_shards,
    _rmut_shard_job_dropped,
    _rmut_shard_matrix_differs_from_tests,
    _rmut_shard_fail_fast,
    _rmut_summary_verify_removed,
    _rmut_summary_verify_ignores_result,
    _rmut_summary_verify_command_differs,
    _rmut_summary_verify_swallows_failure,
    _rmut_re2_verify_removed,
    _rmut_re2_scope_differs_from_tests,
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
    _rmut_re2_summary_does_not_wait_for_shards,
    _rmut_re2_shard_job_dropped,
    _rmut_re2_shard_matrix_differs_from_tests,
    _rmut_re2_shard_fail_fast,
    _rmut_re2_shard_if_always,
    _rmut_re2_verify_ignores_result,
    _rmut_re2_verify_command_differs,
    _rmut_re2_verify_swallows_failure,
    _rmut_publish_waits_for_re2_shards_only,
]


# ---- issue 473：略過重跑的判定與步驟條件 ----
def _decision(doc):
    return _rjob(doc, "classify-tag")["steps"][-1]


def _rmut_step_if(job: str, index: int, value: str | None, label: str):
    def mutate(doc):
        step = _rjob(doc, job)["steps"][index]
        step.pop("if")
        if value is not None:
            step["if"] = value
    mutate.__name__ = f"_rmut_{job.replace('-', '_')}_step{index}_{label}"
    return mutate


def _rmut_reuse_write_permission(doc):
    _rjob(doc, "classify-tag")["permissions"]["contents"] = "write"


def _rmut_reuse_drops_actions_permission(doc):
    del _rjob(doc, "classify-tag")["permissions"]["actions"]


def _rmut_reuse_output_constant(doc):
    _rjob(doc, "classify-tag")["outputs"]["reuse_tests"] = "true"


def _rmut_reuse_decision_removed(doc):
    _rjob(doc, "classify-tag")["steps"].pop()


def _rmut_reuse_decision_any_event(doc):
    del _decision(doc)["if"]


def _rmut_reuse_decision_continue_on_error(doc):
    _decision(doc)["continue-on-error"] = True


def _rmut_publish_skips_on_reuse(doc):
    _rjob(doc, "publish")["if"] = _rjob(doc, "publish")["if"].replace(" }}", f" && {REUSE_NOT_TRUE} }}}}")


RELEASE_SPLIT_MUTATIONS.extend([
    _rmut_reuse_write_permission, _rmut_reuse_drops_actions_permission, _rmut_reuse_output_constant,
    _rmut_reuse_decision_removed, _rmut_reuse_decision_any_event,
    _rmut_reuse_decision_continue_on_error, _rmut_publish_skips_on_reuse,
    *(_rmut_step_if(job, 0, None, "loses_condition") for job in RELEASE_ALL_TEST_JOBS),
    *(_rmut_step_if(job, -2, REUSE_STEP_IF.replace("!=", "=="), "condition_inverted") for job in RELEASE_ALL_TEST_JOBS),
    *(_rmut_step_if(job, -1, REUSE_STEP_IF, "upload_loses_not_cancelled") for job in RELEASE_RUN_JOBS),
    *(_rmut_step_if(job, -1, NOT_CANCELLED, "upload_loses_reuse") for job in RELEASE_RUN_JOBS),
])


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
    for step in [*doc["jobs"][RELEASE_SHARD_JOB]["steps"], *doc["jobs"]["publish-pytest"]["steps"], *doc["jobs"]["publish"]["steps"]]:
        step["name"] = f"{step.get('name', 'step')}（no re2；redos；pytest）"
    _assert_release_publish_split(doc, _load_yaml(TESTS_YML))


def test_no_continue_on_error():
    """驗證 rust.yml 中任何 job 或 step 皆未設定 continue-on-error: true；
    tests.yml 的整套 pytest 各 job（分批、匯總、re2、Windows）同樣不得以 continue-on-error 放行（逐項不變式見 `_assert_tests_pytest_split`）。"""
    tests_doc = _load_yaml(TESTS_YML)
    # 凍結鎖登記的 nodeid 不得變弱：原本在此斷言的「兩遍＋鎖檢查 !cancelled()」改由結構不變式一併檢查。
    _assert_tests_pytest_split(tests_doc)
    _assert_windows_pytest_split(tests_doc)
    # release.yml 的 publish 測試 gate 是相同的分批結構：發布鏈上的 job 與步驟都不得以 continue-on-error 放行。
    _assert_release_publish_split(_load_yaml(RELEASE_YML), tests_doc)
    for job_name in ("pytest-shard", "pytest", "pytest-re2", "pytest-windows-shard", "pytest-windows"):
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
    """驗證 tests.yml 執行整套 pytest 與匯總的 job 的 python-version 都釘為 '3.12.3'（§0.7 argparse 方言基準）。"""
    doc = _load_yaml(TESTS_YML)
    jobs = doc.get("jobs", {})
    for job_name in ("pytest-shard", "pytest", "pytest-re2", "pytest-windows-shard", "pytest-windows"):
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
    job = _load_yaml(TESTS_YML)["jobs"]["pytest-windows-shard"]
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

    job = _load_yaml(TESTS_YML)["jobs"]["pytest-windows-shard"]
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


TESTPILOT_WHEEL_NAME = "testpilot_core-1.0.0-py3-none-any.whl"
TESTPILOT_WHEEL_SHA256 = "06eac66753fccbe0e22dc2b06459c0c2b444ede9253d59a077fc68bd1435233a"
TESTPILOT_PYTEST_CMD = "python3 -m pytest -q tests_testpilot/test_testpilot_plugins.py"


def _assert_testpilot_plugins_job(doc: dict[str, Any]) -> None:
    """tests.yml 的 testpilot-plugins job 不變式：以 SHA-256 釘住 1.0.0 wheel、真跑兩 plugin、限時 ≤10 分、不得略過。"""
    jobs = doc.get("jobs", {})
    assert "testpilot-plugins" in jobs, "tests.yml 缺少 testpilot-plugins job"
    job = jobs["testpilot-plugins"]
    assert job.get("if") == NOT_LABELED, job.get("if")
    assert job.get("runs-on") == "ubuntu-24.04", job.get("runs-on")
    timeout = job.get("timeout-minutes")
    assert type(timeout) is int and 1 <= timeout <= 10, f"testpilot-plugins 逾時必須為 1..10 分鐘：{timeout!r}"
    assert "continue-on-error" not in job, "testpilot-plugins job 不得設定 continue-on-error"
    steps = job.get("steps", [])
    assert steps, "testpilot-plugins 缺少 steps"
    for step in steps:
        assert "continue-on-error" not in step, f"testpilot-plugins 步驟不得設定 continue-on-error：{step}"

    setup_steps = [s for s in steps if isinstance(s, dict) and str(s.get("uses", "")).startswith("actions/setup-python@")]
    assert len(setup_steps) == 1 and setup_steps[0].get("with", {}).get("python-version") == "3.12.3", setup_steps

    run_steps = [s for s in steps if isinstance(s, dict) and "run" in s]
    install_idx = next(
        (i for i, s in enumerate(run_steps) if TESTPILOT_WHEEL_NAME in str(s["run"])),
        None,
    )
    assert install_idx is not None, f"testpilot-plugins 必須下載並安裝 {TESTPILOT_WHEEL_NAME}"
    install_cmd = str(run_steps[install_idx]["run"])
    assert TESTPILOT_WHEEL_SHA256 in install_cmd, "testpilot-plugins 必須以 SHA-256 釘住 testpilot-core 1.0.0 wheel"
    assert "sha256sum -c" in install_cmd, "testpilot-plugins 必須驗證 wheel SHA-256"
    assert "-e reliability/" in install_cmd and "-e regression/" in install_cmd, install_cmd

    test_idx = next(
        (i for i, s in enumerate(run_steps) if TESTPILOT_PYTEST_CMD in str(s["run"])),
        None,
    )
    assert test_idx is not None and test_idx > install_idx, "testpilot-plugins 必須在安裝 1.0.0 後執行真實 plugin 測試"
    test_step = run_steps[test_idx]
    assert "if" not in test_step, "執行 testpilot plugin 測試的步驟不得設條件略過"
    assert "|| true" not in str(test_step["run"]), "執行 testpilot plugin 測試不得吞掉失敗"


def test_tests_workflow_testpilot_plugins_job():
    """驗證 tests.yml 含 testpilot-plugins job，且測試檔硬依賴 testpilot（未安裝時不得 skip）。"""
    _assert_testpilot_plugins_job(_load_yaml(TESTS_YML))
    tree = ast.parse((REPO_ROOT / "tests_testpilot" / "test_testpilot_plugins.py").read_text(encoding="utf-8"))
    top_imports = {
        alias.name
        for node in tree.body
        if isinstance(node, ast.Import)
        for alias in node.names
    }
    assert "testpilot" in top_imports, "test_testpilot_plugins.py 必須在頂層硬 import testpilot"
    call_names = {_call_name(node) for node in ast.walk(tree) if isinstance(node, ast.Call)}
    assert not any(name.endswith("importorskip") for name in call_names), call_names


def _tpmut_drop_job(doc: dict[str, Any]) -> None:
    del doc["jobs"]["testpilot-plugins"]


def _tpmut_timeout_over_10(doc: dict[str, Any]) -> None:
    doc["jobs"]["testpilot-plugins"]["timeout-minutes"] = 11


def _tpmut_continue_on_error(doc: dict[str, Any]) -> None:
    doc["jobs"]["testpilot-plugins"]["steps"][-1]["continue-on-error"] = True


def _tpmut_drop_sha_check(doc: dict[str, Any]) -> None:
    step = next(s for s in doc["jobs"]["testpilot-plugins"]["steps"] if TESTPILOT_WHEEL_NAME in str(s.get("run", "")))
    step["run"] = step["run"].replace("sha256sum -c", "echo skip-sha")


def _tpmut_wrong_wheel_version(doc: dict[str, Any]) -> None:
    step = next(s for s in doc["jobs"]["testpilot-plugins"]["steps"] if TESTPILOT_WHEEL_NAME in str(s.get("run", "")))
    step["run"] = step["run"].replace("1.0.0", "0.4.0")


def _tpmut_swallow_pytest_failure(doc: dict[str, Any]) -> None:
    step = next(s for s in doc["jobs"]["testpilot-plugins"]["steps"] if TESTPILOT_PYTEST_CMD in str(s.get("run", "")))
    step["run"] = step["run"] + " || true"


@pytest.mark.parametrize(
    "mutation",
    [
        _tpmut_drop_job,
        _tpmut_timeout_over_10,
        _tpmut_continue_on_error,
        _tpmut_drop_sha_check,
        _tpmut_wrong_wheel_version,
        _tpmut_swallow_pytest_failure,
    ],
    ids=lambda fn: fn.__name__.removeprefix("_tpmut_"),
)
def test_testpilot_plugins_job_invariants_reject_mutation(mutation):
    original = _load_yaml(TESTS_YML)
    _assert_testpilot_plugins_job(original)
    mutated = copy.deepcopy(original)
    mutation(mutated)
    assert mutated != original
    with pytest.raises(AssertionError):
        _assert_testpilot_plugins_job(mutated)
