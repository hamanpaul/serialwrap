"""Task P2-T13: pytest 資源報告、平台 SKIP 閘門與 Windows collection 測試。

依據 Stage 0 測試基礎計畫 Task 13 規範（TST-D-4、R5-F3、R5-F4），驗證：
- 模組層 pytestmark AST 解析與 Windows 排除判定
- core_portable 平台 SKIP 閘門（升級 exit 1）
- 資源與平台計數彙總報告（含 not_collected_platform）
- deployed_content 測量欄位（R5-F4）
- l1-results.v1 格式欄位與執行結果收集（R5-F3）
- 既有 conftest hook 單一定義守衛
- GitHub workflow Windows 相關 jobs
"""
from __future__ import annotations

import ast
import hashlib
import json
import os
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

import pytest
import yaml

pytestmark = [pytest.mark.core_portable]


@pytest.mark.memory_only
def test_platform_skip_regex_matches_p0() -> None:
    """resource_report.PLATFORM_SKIP_RE 與 P0 test_resource_markers.py 中的平台條件 regex 字串相等。"""
    from tests.test_resource_markers import PLATFORM_COND
    import tests.resource_report as resource_report

    assert resource_report.PLATFORM_SKIP_RE == PLATFORM_COND.pattern


@pytest.mark.memory_only
def test_module_platform_marks_ast(tmp_path: Path) -> None:
    """對暫存檔 pytestmark = [pytest.mark.posix_only, pytest.mark.posix_pty] 回 {"posix_only"}；

    只有 class 層 marker 的檔回空集合；不 import 該檔（檔內含 raise SystemExit 也不觸發）。
    """
    import tests.resource_report as resource_report

    f1 = tmp_path / "test_sample1.py"
    f1.write_text(
        "import pytest\n"
        "pytestmark = [pytest.mark.posix_only, pytest.mark.posix_pty]\n"
        "raise SystemExit(1)\n",
        encoding="utf-8",
    )
    assert resource_report.module_platform_marks(f1) == {"posix_only"}

    f2 = tmp_path / "test_sample2.py"
    f2.write_text(
        "import pytest\n"
        "class TestSample:\n"
        "    pytestmark = [pytest.mark.posix_only]\n"
        "    def test_one(self):\n"
        "        pass\n",
        encoding="utf-8",
    )
    assert resource_report.module_platform_marks(f2) == set()


@pytest.mark.memory_only
def test_should_ignore_on_windows(tmp_path: Path) -> None:
    """模組層 posix_only → True；core_portable／混合平台（模組層無平台 marker）→ False。"""
    import tests.resource_report as resource_report

    f_posix = tmp_path / "test_posix.py"
    f_posix.write_text(
        "import pytest\n"
        "pytestmark = [pytest.mark.posix_only]\n",
        encoding="utf-8",
    )
    assert resource_report.should_ignore_on_windows(f_posix) is True

    f_core = tmp_path / "test_core.py"
    f_core.write_text(
        "import pytest\n"
        "pytestmark = [pytest.mark.core_portable]\n",
        encoding="utf-8",
    )
    assert resource_report.should_ignore_on_windows(f_core) is False

    f_mixed = tmp_path / "test_mixed.py"
    f_mixed.write_text(
        "import pytest\n"
        "# 模組層無平台 marker\n"
        "def test_foo(): pass\n",
        encoding="utf-8",
    )
    assert resource_report.should_ignore_on_windows(f_mixed) is False


@pytest.mark.process_rpc
def test_windows_collection_excludes_posix_modules(tmp_path: Path) -> None:
    """子程序以 monkeypatch os.name='nt' 的 conftest 外掛（-p 載入測試用 plugin 設定 resource_report._FORCE_OS='nt'）

    跑 pytest --collect-only -q tests/test_multiagent_e2e.py tests/test_wal.py：
    無 collection error；報告 not_collected_platform 含 tests/test_multiagent_e2e.py。
    """
    report_file = tmp_path / "resource_report.json"
    plugin_file = tmp_path / "force_nt_plugin.py"
    plugin_file.write_text(
        "try:\n"
        "    import tests.resource_report as rr\n"
        "    rr._FORCE_OS = 'nt'\n"
        "except ImportError:\n"
        "    pass\n",
        encoding="utf-8",
    )
    cmd = [
        sys.executable,
        "-m",
        "pytest",
        "--collect-only",
        "-q",
        "-p",
        "force_nt_plugin",
        "tests/test_multiagent_e2e.py",
        "tests/test_wal.py",
    ]
    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join([str(tmp_path), os.getcwd()])
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(cmd, capture_output=True, text=True, env=env)
    assert res.returncode == 0, f"pytest collect failed: {res.stdout}\n{res.stderr}"

    assert report_file.exists(), f"SW_RESOURCE_REPORT not written: {report_file}"
    data = json.loads(report_file.read_text(encoding="utf-8"))
    assert "tests/test_multiagent_e2e.py" in data.get("not_collected_platform", [])
    provenance = data.get("provenance", {})
    assert provenance.get("schema") == "pytest-l1-provenance.v1"
    assert provenance.get("platform") == "windows"
    git = provenance.get("git", {})
    assert isinstance(git.get("head"), str) and len(git["head"]) == 40
    assert git.get("end", {}).get("head") == git["head"]
    assert type(git.get("clean")) is bool
    assert type(git.get("end", {}).get("clean")) is bool


@pytest.mark.process_rpc
def test_windows_git_snapshot_excludes_only_report_outputs(tmp_path: Path) -> None:
    """Windows pytest provenance 記錄 Git HEAD／dirty，並只排除實際產出的報告檔。"""
    import tests.resource_report_plugin as plugin

    repo = tmp_path / "repo"
    repo.mkdir()
    subprocess.run(["git", "init", "-q", str(repo)], check=True)
    subprocess.run(["git", "-C", str(repo), "config", "user.email", "tests@example.invalid"], check=True)
    subprocess.run(["git", "-C", str(repo), "config", "user.name", "pytest"], check=True)
    tracked = repo / "tracked.txt"
    tracked.write_text("baseline\n", encoding="utf-8")
    subprocess.run(["git", "-C", str(repo), "add", "tracked.txt"], check=True)
    subprocess.run(["git", "-C", str(repo), "commit", "-q", "-m", "baseline"], check=True)

    report = repo / "resource-report.json"
    junit = repo / "junit.xml"
    report.write_text("report\n", encoding="utf-8")
    junit.write_text("junit\n", encoding="utf-8")
    clean = plugin._windows_git_snapshot(repo, [report, junit])
    assert clean["clean"] is True
    assert len(clean["head"]) == 40

    tracked.write_text("modified\n", encoding="utf-8")
    dirty = plugin._windows_git_snapshot(repo, [report, junit])
    assert dirty["head"] == clean["head"]
    assert dirty["clean"] is False


@pytest.mark.process_rpc
def test_core_portable_platform_skip_fails_session(tmp_path: Path) -> None:
    """在 tmp_path 建含 conftest 副本與一個模組層 core_portable＋memory_only、

    函式帶 @pytest.mark.skipif(sys.platform=='win32', reason='x') 的檔：
    session exit 1、報告 core_portable_platform_skips 含該 nodeid。
    """
    test_dir = tmp_path / "sub"
    test_dir.mkdir()
    conftest_src = Path("tests/conftest.py").read_text(encoding="utf-8")
    (test_dir / "conftest.py").write_text(conftest_src, encoding="utf-8")
    (test_dir / "test_sample.py").write_text(
        "import pytest, sys\n"
        "pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]\n"
        "@pytest.mark.skipif(sys.platform == 'win32', reason='x')\n"
        "def test_bad():\n"
        "    pass\n",
        encoding="utf-8",
    )
    report_file = tmp_path / "report.json"
    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join([os.getcwd(), os.path.join(os.getcwd(), "tests")])
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", str(test_dir / "test_sample.py")],
        capture_output=True,
        text=True,
        env=env,
    )
    assert res.returncode == 1, f"Expected exit 1, got {res.returncode}: {res.stdout}\n{res.stderr}"
    assert report_file.exists(), "Report file should exist"
    data = json.loads(report_file.read_text(encoding="utf-8"))
    skips = data.get("core_portable_platform_skips", [])
    assert any("test_bad" in s for s in skips), f"Expected test_bad in skips: {skips}"


@pytest.mark.memory_only
def test_reason_text_not_used() -> None:
    """core_portable 函式以非平台條件 skip（skipif(True, reason='windows docs pending')）

    → 不列入 core_portable_platform_skips（以結構而非 reason 文字判定）。
    """
    import tests.resource_report as resource_report

    mark_non_platform = pytest.mark.skipif(True, reason="windows docs pending")
    assert resource_report.is_platform_skip([mark_non_platform]) is False

    mark_platform = pytest.mark.skipif("sys.platform == 'win32'", reason="windows docs pending")
    assert resource_report.is_platform_skip([mark_platform]) is True

    records = [
        {
            "nodeid": "tests/test_x.py::test_foo",
            "platform": "core_portable",
            "resource": "memory_only",
            "outcome": "skipped",
            "is_platform_skip": False,
        }
    ]
    summary = resource_report.summarize(records, ignored=[], platform="linux")
    assert summary.get("core_portable_platform_skips") == []


@pytest.mark.process_rpc
def test_resource_report_written(tmp_path: Path) -> None:
    """子程序以 SW_RESOURCE_REPORT=<tmp>/r.json 跑 tests/test_wal.py，報告 counts.core_portable.passed > 0。"""
    report_file = tmp_path / "r.json"
    env = dict(os.environ)
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "tests/test_wal.py"],
        capture_output=True,
        text=True,
        env=env,
    )
    assert res.returncode == 0, f"pytest failed: {res.stdout}\n{res.stderr}"
    assert report_file.exists(), f"Report file not written: {report_file}"
    data = json.loads(report_file.read_text(encoding="utf-8"))
    assert data["counts"]["core_portable"]["passed"] > 0


def _install_layout(tmp_path: Path, tag: str) -> dict:
    """建立最小安裝樹並回傳路徑與摘要（R5-F4；Task 10 測試的最小安裝）。

    POSIX：`inst/bin/serialwrap`、`inst/bin/serialwrapd`、旁載 `inst/bin/version.dll`，入口由 `inst/bin` 直接執行。
    Windows（`os.name == "nt"`，realhw/deployed_content.py 的 current-release sidecar 規則）：
    穩定入口目錄 `stable/` 僅含 `serialwrap.exe`、`serialwrapd.exe`、`current-release.json`（指向 `inst`），
    安裝樹 `inst/bin` 含同位元組的 `.exe` 與旁載 `version.dll`（入口目錄不得有旁載，entry_dir_check）。
    """
    base = tmp_path / tag
    inst = base / "inst"
    bin_dir = inst / "bin"
    bin_dir.mkdir(parents=True)
    windows = os.name == "nt"
    cli_name = "serialwrap.exe" if windows else "serialwrap"
    daemon_name = "serialwrapd.exe" if windows else "serialwrapd"
    cli_payload = b"#!/bin/sh\nexit 0\n"
    daemon_payload = b"#!/bin/sh\nexit 0\n"
    (bin_dir / cli_name).write_bytes(cli_payload)
    (bin_dir / daemon_name).write_bytes(daemon_payload)
    for name in (cli_name, daemon_name):
        (bin_dir / name).chmod(0o755)
    (bin_dir / "version.dll").write_bytes(b"sideloaded dummy dll")
    cli_sha = hashlib.sha256(cli_payload).hexdigest()
    daemon_sha = hashlib.sha256(daemon_payload).hexdigest()
    manifest_file = inst / "release-manifest.json"
    manifest_file.write_text(
        json.dumps(
            {
                "schema_version": 1,
                "components": {
                    "cli": {"sha256": cli_sha},
                    "daemon": {"launcher": {"sha256": daemon_sha}, "runtime": {"sha256": daemon_sha}},
                },
            }
        ),
        encoding="utf-8",
    )
    if windows:
        stable = base / "stable"
        stable.mkdir()
        cli_file = stable / cli_name
        cli_file.write_bytes(cli_payload)
        (stable / daemon_name).write_bytes(daemon_payload)
        (stable / "current-release.json").write_text(json.dumps({"dir": inst.relative_to(base).as_posix()}), encoding="utf-8")
    else:
        cli_file = bin_dir / cli_name
    return {
        "cli": cli_file,
        "daemon": bin_dir / daemon_name,
        "inst": inst,
        "manifest_sha": hashlib.sha256(manifest_file.read_bytes()).hexdigest(),
        "daemon_name": daemon_name,
    }


@pytest.mark.process_rpc
def test_resource_report_deployed_content(tmp_path: Path) -> None:
    """以最小安裝（POSIX 與 Windows 兩種版面，見 _install_layout）：

    子程序帶 SERIALWRAP_CLI_EXE、SERIALWRAP_DAEMON_EXE、SW_RESOURCE_REPORT 跑 tests/test_wal.py →
    報告 deployed_content.start 與 .end 的 bundle_tree_sha256 皆等於 tree_digests(inst)[0]（含旁載檔）、
    release_manifest_sha256 == sha256_file(inst/release-manifest.json)；不帶 SERIALWRAP_CLI_EXE 再跑 → deployed_content is None。
    """
    import realhw.deployed_content as deployed_content

    layout = _install_layout(tmp_path, "case1")
    inst = layout["inst"]
    expected_tree_sha, _ = deployed_content.tree_digests(inst)

    report_file1 = tmp_path / "r1.json"
    env1 = dict(os.environ)
    env1["SERIALWRAP_CLI_EXE"] = str(layout["cli"])
    env1["SERIALWRAP_DAEMON_EXE"] = str(layout["daemon"])
    env1["SW_RESOURCE_REPORT"] = str(report_file1)
    res1 = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "tests/test_wal.py"],
        capture_output=True,
        text=True,
        env=env1,
    )
    assert res1.returncode == 0, f"pytest failed: {res1.stdout}\n{res1.stderr}"
    assert report_file1.exists()
    data1 = json.loads(report_file1.read_text(encoding="utf-8"))
    assert "deployed_content" in data1
    dc1 = data1["deployed_content"]
    assert dc1 is not None
    assert dc1["start"]["error"] is None, dc1["start"]
    assert dc1["end"]["error"] is None, dc1["end"]
    assert dc1["start"]["bundle_tree_sha256"] == expected_tree_sha
    assert dc1["end"]["bundle_tree_sha256"] == expected_tree_sha
    assert dc1["start"]["release_manifest_sha256"] == layout["manifest_sha"]
    assert dc1["end"]["release_manifest_sha256"] == layout["manifest_sha"]

    report_file2 = tmp_path / "r2.json"
    env2 = dict(os.environ)
    env2.pop("SERIALWRAP_CLI_EXE", None)
    env2.pop("SERIALWRAP_DAEMON_EXE", None)
    env2["SW_RESOURCE_REPORT"] = str(report_file2)
    res2 = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "tests/test_wal.py"],
        capture_output=True,
        text=True,
        env=env2,
    )
    assert res2.returncode == 0
    assert report_file2.exists()
    data2 = json.loads(report_file2.read_text(encoding="utf-8"))
    assert "deployed_content" in data2
    assert data2["deployed_content"] is None


@pytest.mark.process_rpc
def test_resource_report_contract_blackbox_measures_deployed_content(tmp_path: Path) -> None:
    """回歸（B 輪 L1 證據）：pytest 目標為 tests/contract_blackbox 且設 SW_RESOURCE_REPORT 時，
    報告 deployed_content.start／end 必須為 error is None 的量測結果（非 null）。

    修正前：contract_blackbox conftest 另載 plugin 副本，其 env 快照為 None 而根 conftest 已清除 env，
    deployed_content 恆為 null，P4 登記會把所有 pytest 型案例判為 FAIL。
    """
    import realhw.deployed_content as deployed_content

    layout = _install_layout(tmp_path, "case3")
    inst = layout["inst"]
    expected_tree_sha, _ = deployed_content.tree_digests(inst)

    report_file = tmp_path / "rb.json"
    env = dict(os.environ)
    env["SERIALWRAP_CLI_EXE"] = str(layout["cli"])
    env["SERIALWRAP_DAEMON_EXE"] = str(layout["daemon"])
    env["SW_RESOURCE_REPORT"] = str(report_file)
    # 只做收集（-k 不命中任何案例，exit 5 為 no tests collected）；目的是 sessionstart／sessionfinish 的量測
    res = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "tests/contract_blackbox", "-k", "no_such_case_zz_regression"],
        capture_output=True,
        text=True,
        env=env,
    )
    assert res.returncode in (0, 5), f"pytest failed: {res.stdout}\n{res.stderr}"
    assert report_file.exists()
    data = json.loads(report_file.read_text(encoding="utf-8"))
    dc = data.get("deployed_content")
    assert isinstance(dc, dict), f"deployed_content 不得為 null：{dc!r}"
    for side in ("start", "end"):
        measured = dc[side]
        assert measured["error"] is None, measured
        assert measured["bundle_tree_sha256"] == expected_tree_sha
        assert measured["release_manifest_sha256"] == layout["manifest_sha"]


@pytest.mark.process_rpc
def test_resource_report_cli_without_daemon_env_unmeasured(tmp_path: Path) -> None:
    """同上但不設 SERIALWRAP_DAEMON_EXE → start／end.error == "daemon_env_missing"、digest 皆 None；
    daemon 設為安裝樹外的檔案 → error == "daemon_outside_install"。

    repo 外的 daemon 一律建在 tmp_path 內（P2-T13 審查修正：原測試會把 stub 寫進 tests/contract_blackbox/bin，
    與 P3 追蹤路徑衝突並被複製進 Windows staging）。
    """
    layout = _install_layout(tmp_path, "case2")

    # Case 1: SERIALWRAP_DAEMON_EXE 未設
    report1 = tmp_path / "r1.json"
    env1 = dict(os.environ)
    env1["SERIALWRAP_CLI_EXE"] = str(layout["cli"])
    env1.pop("SERIALWRAP_DAEMON_EXE", None)
    env1["SW_RESOURCE_REPORT"] = str(report1)
    res1 = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "tests/test_wal.py"],
        capture_output=True,
        text=True,
        env=env1,
    )
    assert res1.returncode == 0, res1.stdout + res1.stderr
    assert report1.exists()
    d1 = json.loads(report1.read_text(encoding="utf-8"))
    dc1 = d1.get("deployed_content")
    assert dc1 is not None
    assert dc1["start"]["error"] == "daemon_env_missing"
    assert dc1["end"]["error"] == "daemon_env_missing"
    assert dc1["start"]["bundle_tree_sha256"] is None
    assert dc1["end"]["bundle_tree_sha256"] is None

    # Case 2: SERIALWRAP_DAEMON_EXE 設為安裝樹外的檔案（建在 tmp_path，不寫入 repo）
    outside_dir = tmp_path / "outside"
    outside_dir.mkdir()
    outside_daemon = outside_dir / layout["daemon_name"]
    outside_daemon.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    outside_daemon.chmod(0o755)

    report2 = tmp_path / "r2.json"
    env2 = dict(os.environ)
    env2["SERIALWRAP_CLI_EXE"] = str(layout["cli"])
    env2["SERIALWRAP_DAEMON_EXE"] = str(outside_daemon)
    env2["SW_RESOURCE_REPORT"] = str(report2)
    res2 = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "tests/test_wal.py"],
        capture_output=True,
        text=True,
        env=env2,
    )
    assert report2.exists()
    d2 = json.loads(report2.read_text(encoding="utf-8"))
    dc2 = d2.get("deployed_content")
    assert dc2 is not None
    assert dc2["start"]["error"] == "daemon_outside_install"
    assert dc2["end"]["error"] == "daemon_outside_install"


@pytest.mark.process_rpc
def test_windows_com_never_counted_without_device(tmp_path: Path) -> None:
    """無 SW_TEST_COM_PAIR 時，windows_com 項目不得計為 passed（P0 T14 第 6 條；§11.2 不以模擬代替 windows_com）。

    P2-T13 審查修正：原測試只餵空清單（空轉）。現況 tests/ 有八個檔使用 windows_com（已知清單鎖定，新增者須審閱），
    本測試實際以缺 device 的環境執行它們，斷言 resources.windows_com.passed == 0 且至少有一個 skipped。
    （計畫 Task 13 寫「本 Stage 無 windows_com 的 tests/ item」與現況不符，差異已於 PR 說明記錄。）
    """
    import tests.resource_report as resource_report  # noqa: F401  （確認模組可載入）

    # tests/test_p1oc_drain_stalled.py：P1-OC-T4 新增，已審閱——TestWindowsNativeDrainStalled 經
    # sw_core.serial_port.open_serial_port 於 SW_TEST_COM_PAIR 指定的真實 COM 上以 pyserial 後端開啟
    # （非 socket、非記憶體替身；唯一 monkeypatch 為寫入逾時常數），缺 device 時 skip，符合 windows_com 定義。
    known = {
        # 此模組的 Windows 原生 daemon 管理案例使用 SW_TEST_COM_PAIR 指定的 COM 後端；缺 pair 時案例會 skip。
        "tests/contract_blackbox/test_cli_mgmt_daemon.py",
        # slice22 fixture 以 Windows serial backend 開 COM20；Telnet console 本身走 loopback TCP，無 DUT pair 會 skip。
        "tests/contract_blackbox/slice22/test_console_telnet.py",
        # slice22 fixture 以 Windows serial backend 開 COM20；interactive lease 的 DUT I/O 依賴該 pair，無 pair 會 skip。
        "tests/contract_blackbox/slice22/test_interactive_lease.py",
        # P8 Task 11：真實 CreateFileW 獨占 COM20；無原生 Windows／com0com pair 會 SKIP，不計為 passed。
        "tests/contract_blackbox/test_s24_device_handoff_windows.py",
        # 以 PySerial 在 SW_TEST_COM_PAIR 指定的 COM 上驗證 drain stall；無 pair 時不算 windows_com PASS。
        "tests/test_p1oc_drain_stalled.py",
        # spike1 裝置保護案例會以真實 COM 驗證跨 process holder；無 pair 時 skip。
        "tests/test_spike1_remaining.py",
        # Stage 0 UART exclusive 案例開啟並檢查 SW_TEST_COM_PAIR 的 Windows COM handle。
        "tests/test_stage0_uart_exclusive.py",
        # P9-T4（BO-P9-15）：真 COM 測試在 TestRealComPair，以 CreateFileW 驗證獨占；格式檢查在
        # TestComPairFormat（core_portable／memory_only），不開 COM。
        "tests/test_stage3_release_check_windows_com.py",
    }
    users: set[str] = set()
    for path in sorted(Path("tests").rglob("test_*.py")):
        tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
        for node in ast.walk(tree):
            if (
                isinstance(node, ast.Attribute)
                and node.attr == "windows_com"
                and isinstance(node.value, ast.Attribute)
                and node.value.attr == "mark"
            ):
                users.add(path.as_posix())
                break
    assert users == known, f"windows_com 使用檔與已知清單不符（新增者須審閱）：{sorted(users)}"

    report_file = tmp_path / "r.json"
    env = dict(os.environ)
    env.pop("SW_TEST_COM_PAIR", None)
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "-m", "windows_com", *sorted(known)],
        capture_output=True,
        text=True,
        env=env,
    )
    assert report_file.exists(), res.stdout + res.stderr
    data = json.loads(report_file.read_text(encoding="utf-8"))
    assert data["resources"]["windows_com"]["passed"] == 0, data["resources"]["windows_com"]
    assert data["resources"]["windows_com"]["skipped"] >= 1, data["resources"]["windows_com"]


@pytest.mark.memory_only
def test_single_hook_definitions() -> None:
    """AST 掃 tests/conftest.py：pytest_collection_modifyitems、pytest_sessionfinish、

    pytest_configure 各至多一個頂層定義；檔中不出現 platform_resources.yaml。
    """
    conftest_path = Path("tests/conftest.py")
    tree = ast.parse(conftest_path.read_text(encoding="utf-8"))
    hook_counts: dict[str, int] = {
        "pytest_collection_modifyitems": 0,
        "pytest_sessionfinish": 0,
        "pytest_configure": 0,
    }
    for node in tree.body:
        if isinstance(node, ast.FunctionDef) and node.name in hook_counts:
            hook_counts[node.name] += 1

    for hook_name, count in hook_counts.items():
        assert count <= 1, f"Hook {hook_name} defined {count} times (must be <= 1)"

    assert "platform_resources.yaml" not in conftest_path.read_text(encoding="utf-8")


@pytest.mark.memory_only
def test_workflow_has_windows_jobs() -> None:
    """解析 .github/workflows/tests.yml：

    有 pytest-windows-shard（runs-on: windows-latest、指令含 -m "core_portable or windows_native" 與 SW_RESOURCE_REPORT）
    由 pytest-windows 匯總，
    與 windows-com-selfhosted（runs-on 含 self-hosted 與 serialwrap-com、有 label 條件）。
    """
    wf_path = Path(".github/workflows/tests.yml")
    assert wf_path.exists(), f"{wf_path} does not exist"
    data = yaml.safe_load(wf_path.read_text(encoding="utf-8"))
    jobs = data.get("jobs", {})

    assert "pytest-windows" in jobs, "Missing pytest-windows job in workflow"
    assert jobs["pytest-windows"]["needs"] == ["pytest-windows-shard"], "pytest-windows 匯總 Windows 各批"
    pw_job = jobs["pytest-windows-shard"]
    assert pw_job.get("runs-on") == "windows-latest"
    pw_steps_text = yaml.dump(pw_job.get("steps", []))
    assert "core_portable or windows_native" in pw_steps_text
    assert "SW_RESOURCE_REPORT" in pw_steps_text

    assert "windows-com-selfhosted" in jobs, "Missing windows-com-selfhosted job in workflow"
    wc_job = jobs["windows-com-selfhosted"]
    runs_on = wc_job.get("runs-on", [])
    if isinstance(runs_on, str):
        runs_on = [runs_on]
    assert "self-hosted" in runs_on
    assert "serialwrap-com" in runs_on
    cond = str(wc_job.get("if", ""))
    assert "run-windows-com" in cond or "workflow_dispatch" in cond


@pytest.mark.process_rpc
def test_resource_report_l1_results_fields(tmp_path: Path) -> None:
    """在 tmp_path 建 conftest 副本＋一檔三函式 test_a（pass）、test_b（skipif(True, reason='x')）、test_c（pass），

    以 -k "not test_c" 與 SW_RESOURCE_REPORT=<tmp>/r.json 執行：
    報告 schema_version == 2、format == "l1-results.v1"、collected == [<a>, <b>]（-k 篩掉者不在 collected）、
    deselected == [<c>]、results 恰兩列且 <b> 的 outcome == "skipped"、skip_kind == "other"、
    exit_code == 0、finished is True、argv 含 "-k"。
    """
    test_dir = tmp_path / "sub"
    test_dir.mkdir()
    conftest_src = Path("tests/conftest.py").read_text(encoding="utf-8")
    (test_dir / "conftest.py").write_text(conftest_src, encoding="utf-8")
    (test_dir / "test_items.py").write_text(
        "import pytest\n"
        "pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]\n"
        "def test_a(): pass\n"
        "@pytest.mark.skipif(True, reason='x')\n"
        "def test_b(): pass\n"
        "def test_c(): pass\n",
        encoding="utf-8",
    )
    report_file = tmp_path / "r.json"
    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join([os.getcwd(), os.path.join(os.getcwd(), "tests")])
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "-k", "not test_c", str(test_dir / "test_items.py")],
        capture_output=True,
        text=True,
        env=env,
    )
    assert res.returncode == 0, f"pytest failed: {res.stdout}\n{res.stderr}"
    assert report_file.exists()
    d = json.loads(report_file.read_text(encoding="utf-8"))
    assert d.get("schema_version") == 2
    assert d.get("format") == "l1-results.v1"
    assert d.get("finished") is True
    assert d.get("exit_code") == 0
    assert any("-k" in str(arg) for arg in d.get("argv", []))

    collected = d.get("collected", [])
    deselected = d.get("deselected", [])
    assert any("test_a" in nodeid for nodeid in collected)
    assert any("test_b" in nodeid for nodeid in collected)
    assert not any("test_c" in nodeid for nodeid in collected)
    assert any("test_c" in nodeid for nodeid in deselected)

    results = d.get("results", [])
    assert len(results) == 2
    res_b = next((r for r in results if "test_b" in r["nodeid"]), None)
    assert res_b is not None
    assert res_b["outcome"] == "skipped"
    assert res_b["skip_kind"] == "other"


@pytest.mark.process_rpc
def test_resource_report_phase_outcomes(tmp_path: Path) -> None:
    """fixture setup 拋例外的函式 → 該列 outcome == "error"、phases.setup == "failed"；

    teardown 拋例外而 call 通過 → error；xfail(strict=False) 而通過 → xpassed；報告 exit_code == 1。
    """
    test_dir = tmp_path / "sub"
    test_dir.mkdir()
    conftest_src = Path("tests/conftest.py").read_text(encoding="utf-8")
    (test_dir / "conftest.py").write_text(conftest_src, encoding="utf-8")
    (test_dir / "test_phases.py").write_text(
        "import pytest\n"
        "pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]\n"
        "@pytest.fixture\n"
        "def bad_setup():\n"
        "    raise RuntimeError('setup failed')\n"
        "@pytest.fixture\n"
        "def bad_teardown():\n"
        "    yield\n"
        "    raise RuntimeError('teardown failed')\n"
        "def test_setup_err(bad_setup): pass\n"
        "def test_teardown_err(bad_teardown): pass\n"
        "@pytest.mark.xfail(strict=False)\n"
        "def test_xpass(): pass\n",
        encoding="utf-8",
    )
    report_file = tmp_path / "r.json"
    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join([os.getcwd(), os.path.join(os.getcwd(), "tests")])
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", str(test_dir / "test_phases.py")],
        capture_output=True,
        text=True,
        env=env,
    )
    assert res.returncode == 1, f"Expected exit code 1, got {res.returncode}"
    assert report_file.exists()
    d = json.loads(report_file.read_text(encoding="utf-8"))
    assert d.get("exit_code") == 1
    results = {r["nodeid"].split("::")[-1]: r for r in d.get("results", [])}

    r_setup = results.get("test_setup_err")
    assert r_setup is not None
    assert r_setup["outcome"] == "error"
    assert r_setup["phases"]["setup"] == "failed"

    r_teardown = results.get("test_teardown_err")
    assert r_teardown is not None
    assert r_teardown["outcome"] == "error"
    assert r_teardown["phases"]["teardown"] == "failed"

    r_xpass = results.get("test_xpass")
    assert r_xpass is not None
    assert r_xpass["outcome"] == "xpassed"


@pytest.mark.process_rpc
def test_resource_report_interrupted_not_finished(tmp_path: Path) -> None:
    """子程序第二個測試內 raise KeyboardInterrupt：

    報告存在、finished is True 但 exit_code == 2，且 results 只有已執行列；
    以 l1_judge.judge(report, [<a>, <b>, <c>], platform=…) → INSUFFICIENT，
    reasons 含 "runner exit 2" 與 not_run 非空。
    """
    import tests.acceptance.l1_judge as l1_judge

    test_dir = tmp_path / "sub"
    test_dir.mkdir()
    conftest_src = Path("tests/conftest.py").read_text(encoding="utf-8")
    (test_dir / "conftest.py").write_text(conftest_src, encoding="utf-8")
    (test_dir / "test_flow.py").write_text(
        "import pytest\n"
        "pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]\n"
        "def test_1(): pass\n"
        "def test_2(): raise KeyboardInterrupt()\n"
        "def test_3(): pass\n",
        encoding="utf-8",
    )
    report_file = tmp_path / "r.json"
    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join([os.getcwd(), os.path.join(os.getcwd(), "tests")])
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", str(test_dir / "test_flow.py")],
        capture_output=True,
        text=True,
        env=env,
    )
    assert res.returncode == 2
    assert report_file.exists()
    report = json.loads(report_file.read_text(encoding="utf-8"))
    assert report.get("finished") is True
    assert report.get("exit_code") == 2
    results = report.get("results", [])
    assert len(results) <= 2

    # P2-T13 修正：pytest 的 nodeid 相對於 rootdir（本測試的 sub 目錄，例如 test_flow.py::test_1），
    # 不是絕對路徑；原草稿以絕對路徑組必要集合，與 pytest 實際 nodeid 永不相符，會把三個案例都判成 missing。
    # 必要集合改取報告的收集清單（plan：collected 為 session.items 的 nodeid），仍為三個案例。
    nodeids = list(report["collected"])
    assert len(nodeids) == 3
    # 平台取報告本身記錄的執行平台（Windows 上為 windows）；hard-code linux 會使判定成為 INVALID（P2-T13 審查修正）。
    verdict = l1_judge.judge(report, nodeids, platform=report["platform"])
    assert verdict["verdict"] == "INSUFFICIENT"
    assert any("runner exit 2" in r for r in verdict.get("reasons", []))
    assert len(verdict.get("not_run", [])) > 0


@pytest.mark.process_rpc
def test_regen_lock_base_check_detects_removal(tmp_path: Path) -> None:
    """暫存 git repo：commit 1 鎖檔含 s0_bc.linux=[a,b]；commit 2 改為 [a]

    → regen_lock.py --check --base HEAD~1 exit 1、stdout 含 b；
    --allow-removal b → exit 0 但仍列出；只增為 [a,b,c] → exit 0；改 selector.argv → exit 1。
    """
    repo_dir = tmp_path / "repo"
    repo_dir.mkdir()
    subprocess.run(["git", "init"], cwd=repo_dir, check=True, capture_output=True)
    subprocess.run(["git", "config", "user.name", "Test"], cwd=repo_dir, check=True)
    subprocess.run(["git", "config", "user.email", "test@example.com"], cwd=repo_dir, check=True)

    acc_dir = repo_dir / "tests" / "acceptance"
    acc_dir.mkdir(parents=True)
    shutil.copy("tests/acceptance/regen_lock.py", acc_dir / "regen_lock.py")
    # 預設 --check 同時驗案例鎖（P2-T13 審查修正：缺案例清單即失敗），故一併複製一致的案例檔。
    for name in ("cases.yaml", "cases.lock.json", "cases.counts.json"):
        shutil.copy(f"tests/acceptance/{name}", acc_dir / name)

    lock_file = acc_dir / "l1_required.lock.json"
    init_lock = {
        "schema_version": 1,
        "sets": {
            "s0_bc": {
                "linux": {
                    "selector": {"argv": ["-q", "tests/test_wal.py"], "paths": ["tests/test_wal.py"], "markexpr": ""},
                    "nodeids": ["tests/test_wal.py::test_a", "tests/test_wal.py::test_b"],
                }
            }
        },
    }
    lock_file.write_text(json.dumps(init_lock, indent=2), encoding="utf-8")
    subprocess.run(["git", "add", "."], cwd=repo_dir, check=True, capture_output=True)
    subprocess.run(["git", "commit", "-m", "init lock"], cwd=repo_dir, check=True, capture_output=True)

    # commit 2: 移除 b
    mod_lock = {
        "schema_version": 1,
        "sets": {
            "s0_bc": {
                "linux": {
                    "selector": {"argv": ["-q", "tests/test_wal.py"], "paths": ["tests/test_wal.py"], "markexpr": ""},
                    "nodeids": ["tests/test_wal.py::test_a"],
                }
            }
        },
    }
    lock_file.write_text(json.dumps(mod_lock, indent=2), encoding="utf-8")
    subprocess.run(["git", "add", "."], cwd=repo_dir, check=True, capture_output=True)
    subprocess.run(["git", "commit", "-m", "removed b"], cwd=repo_dir, check=True, capture_output=True)

    # 執行 check 應 exit 1 且輸出含 b
    cmd1 = [sys.executable, str(acc_dir / "regen_lock.py"), "--check", "--base", "HEAD~1"]
    res1 = subprocess.run(cmd1, cwd=repo_dir, capture_output=True, text=True)
    assert res1.returncode == 1, f"Expected exit 1, got {res1.returncode}: {res1.stdout}\n{res1.stderr}"
    assert "test_b" in res1.stdout or "test_b" in res1.stderr

    # --allow-removal 三元組（s0_bc:linux:b）應 exit 0；裸 nodeid 已不被接受（見 test_regen_lock_allow_removal_is_scoped_to_set_and_platform）
    cmd2 = [sys.executable, str(acc_dir / "regen_lock.py"), "--check", "--base", "HEAD~1", "--allow-removal", "s0_bc:linux:tests/test_wal.py::test_b"]
    res2 = subprocess.run(cmd2, cwd=repo_dir, capture_output=True, text=True)
    assert res2.returncode == 0, f"Expected exit 0 with allow-removal: {res2.stdout}\n{res2.stderr}"

    # 只增 [a, b, c] 應 exit 0
    add_lock = {
        "schema_version": 1,
        "sets": {
            "s0_bc": {
                "linux": {
                    "selector": {"argv": ["-q", "tests/test_wal.py"], "paths": ["tests/test_wal.py"], "markexpr": ""},
                    "nodeids": ["tests/test_wal.py::test_a", "tests/test_wal.py::test_b", "tests/test_wal.py::test_c"],
                }
            }
        },
    }
    lock_file.write_text(json.dumps(add_lock, indent=2), encoding="utf-8")
    res3 = subprocess.run(cmd1, cwd=repo_dir, capture_output=True, text=True)
    assert res3.returncode == 0, f"Expected exit 0 for add-only: {res3.stdout}\n{res3.stderr}"

    # 修改 selector.argv 應 exit 1
    chg_sel_lock = {
        "schema_version": 1,
        "sets": {
            "s0_bc": {
                "linux": {
                    "selector": {"argv": ["-q", "tests/test_other.py"], "paths": ["tests/test_wal.py"], "markexpr": ""},
                    "nodeids": ["tests/test_wal.py::test_a", "tests/test_wal.py::test_b", "tests/test_wal.py::test_c"],
                }
            }
        },
    }
    lock_file.write_text(json.dumps(chg_sel_lock, indent=2), encoding="utf-8")
    res4 = subprocess.run(cmd1, cwd=repo_dir, capture_output=True, text=True)
    assert res4.returncode == 1, f"Expected exit 1 for selector change: {res4.stdout}\n{res4.stderr}"


@pytest.mark.process_rpc
def test_regen_lock_allow_removal_is_scoped_to_set_and_platform(tmp_path: Path) -> None:
    """移除核准須為 set_id:platform:nodeid 三元組（sol d82d146 Medium 之修正；先寫反例，修正前必 FAIL）。

    真實 L1 鎖（HEAD 版）中 cargo:sw-pal::proc_scan::posix_tty_holder_scan_reports_unknown_on_unreadable_fd_tree
    列於 s1a_cargo.linux。commit 2 僅自 s1a_cargo.linux 移除它：
    - 只授權 Windows 的三元組（s1a_cargo:windows:…）→ 必須 exit 1，且輸出指名 s1a_cargo.linux；
    - 舊式裸 nodeid 授權同一移除 → 必須被拒（非 exit 0；舊版因只比對 nodeid 而放行）；
    - s1a_cargo:linux:… 三元組 → exit 0。
    """
    nid = "cargo:sw-pal::proc_scan::posix_tty_holder_scan_reports_unknown_on_unreadable_fd_tree"
    real_lock = json.loads(Path("tests/acceptance/l1_required.lock.json").read_text(encoding="utf-8"))
    assert nid in real_lock["sets"]["s1a_cargo"]["linux"]["nodeids"], "前提：反例 nodeid 須為 s1a_cargo.linux 必要集合成員"

    repo_dir = tmp_path / "repo"
    repo_dir.mkdir()
    subprocess.run(["git", "init"], cwd=repo_dir, check=True, capture_output=True)
    subprocess.run(["git", "config", "user.name", "Test"], cwd=repo_dir, check=True)
    subprocess.run(["git", "config", "user.email", "test@example.com"], cwd=repo_dir, check=True)
    acc_dir = repo_dir / "tests" / "acceptance"
    acc_dir.mkdir(parents=True)
    shutil.copy("tests/acceptance/regen_lock.py", acc_dir / "regen_lock.py")
    for name in ("cases.yaml", "cases.lock.json", "cases.counts.json"):
        shutil.copy(f"tests/acceptance/{name}", acc_dir / name)

    lock_file = acc_dir / "l1_required.lock.json"
    lock_file.write_text(json.dumps(real_lock, indent=2), encoding="utf-8")
    subprocess.run(["git", "add", "."], cwd=repo_dir, check=True, capture_output=True)
    subprocess.run(["git", "commit", "-m", "base lock"], cwd=repo_dir, check=True, capture_output=True)

    head_lock = json.loads(json.dumps(real_lock))
    head_lock["sets"]["s1a_cargo"]["linux"]["nodeids"].remove(nid)
    lock_file.write_text(json.dumps(head_lock, indent=2), encoding="utf-8")
    subprocess.run(["git", "add", "."], cwd=repo_dir, check=True, capture_output=True)
    subprocess.run(["git", "commit", "-m", "drop linux nodeid"], cwd=repo_dir, check=True, capture_output=True)

    script = str(acc_dir / "regen_lock.py")

    def _check(*allow: str) -> subprocess.CompletedProcess[str]:
        cmd = [sys.executable, script, "--check", "--base", "HEAD~1"]
        for token in allow:
            cmd += ["--allow-removal", token]
        return subprocess.run(cmd, cwd=repo_dir, capture_output=True, text=True, encoding="utf-8")

    windows_only = _check(f"s1a_cargo:windows:{nid}")
    assert windows_only.returncode == 1, f"Windows 授權不得放行 Linux 移除：{windows_only.stdout}\n{windows_only.stderr}"
    assert "s1a_cargo.linux" in windows_only.stdout + windows_only.stderr

    bare = _check(nid)
    assert bare.returncode != 0, f"裸 nodeid 不得授權移除（須為三元組）：{bare.stdout}\n{bare.stderr}"

    linux_ok = _check(f"s1a_cargo:linux:{nid}")
    assert linux_ok.returncode == 0, f"三元組授權應放行：{linux_ok.stdout}\n{linux_ok.stderr}"


@pytest.mark.process_rpc
def test_resource_report_plugin_works_under_confcutdir(tmp_path: Path) -> None:
    """在 tmp/'sub' 建 conftest.py（只以 spec_from_file_location 載入 <repo>/tests/resource_report_plugin.py 並 register，寫法同 P3 黑箱 conftest）

    與一個模組層 core_portable 的 passing 測試；
    子程序 python3 -m pytest -q <tmp>/sub --confcutdir=<tmp>/sub -p no:cacheprovider 帶 SW_RESOURCE_REPORT=<tmp>/r.json
    → 檔存在、format == "l1-results.v1"、finished is True、collected 為該 1 個 nodeid；
    子程序 sys.modules 不含 sw_core；完整 pytest tests/test_wal.py 時 sw_resource_report 只註冊一次（results 無重複列）。
    """
    sub_dir = tmp_path / "sub"
    sub_dir.mkdir()
    plugin_path = Path("tests/resource_report_plugin.py").resolve()
    (sub_dir / "conftest.py").write_text(
        "import importlib.util\n"
        f"spec = importlib.util.spec_from_file_location('sw_resource_report', r'{plugin_path}')\n"
        "mod = importlib.util.module_from_spec(spec)\n"
        "spec.loader.exec_module(mod)\n"
        "def pytest_configure(config):\n"
        "    if not config.pluginmanager.has_plugin('sw_resource_report'):\n"
        "        config.pluginmanager.register(mod, 'sw_resource_report')\n",
        encoding="utf-8",
    )
    (sub_dir / "test_one.py").write_text(
        "import sys\n"
        "import pytest\n"
        "pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]\n"
        "def test_standalone():\n"
        "    assert not any(m == 'sw_core' or m.startswith('sw_core.') for m in sys.modules)\n",
        encoding="utf-8",
    )
    report_file = tmp_path / "r.json"
    env = dict(os.environ)
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(
        [
            sys.executable,
            "-m",
            "pytest",
            "-q",
            str(sub_dir),
            f"--confcutdir={sub_dir}",
            "-p",
            "no:cacheprovider",
        ],
        capture_output=True,
        text=True,
        env=env,
    )
    assert res.returncode == 0, f"pytest under confcutdir failed: {res.stdout}\n{res.stderr}"
    assert report_file.exists()
    d = json.loads(report_file.read_text(encoding="utf-8"))
    assert d.get("format") == "l1-results.v1"
    assert d.get("finished") is True
    assert len(d.get("collected", [])) == 1

    report_file_full = tmp_path / "r_full.json"
    env_full = dict(os.environ)
    env_full["SW_RESOURCE_REPORT"] = str(report_file_full)
    res_full = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "tests/test_wal.py"],
        capture_output=True,
        text=True,
        env=env_full,
    )
    assert res_full.returncode == 0
    assert report_file_full.exists()
    d_full = json.loads(report_file_full.read_text(encoding="utf-8"))
    nodeids = [r["nodeid"] for r in d_full.get("results", [])]
    assert len(nodeids) == len(set(nodeids)), "Duplicate nodeids found in results"


def _conftest_registering_plugin(path: Path) -> str:
    """回傳子目錄 conftest 內容：只以路徑載入報告外掛並註冊（寫法同 P3 黑箱 conftest）。"""
    plugin_path = Path("tests/resource_report_plugin.py").resolve()
    return (
        "import importlib.util\n"
        f"spec = importlib.util.spec_from_file_location('sw_resource_report', r'{plugin_path}')\n"
        "mod = importlib.util.module_from_spec(spec)\n"
        "spec.loader.exec_module(mod)\n"
        "def pytest_configure(config):\n"
        "    if not config.pluginmanager.has_plugin('sw_resource_report'):\n"
        "        config.pluginmanager.register(mod, 'sw_resource_report')\n"
    )


@pytest.mark.process_rpc
def test_resource_report_subtest_failure_marks_row(tmp_path: Path) -> None:
    """pytest 9 subtest 失敗 → 父列 outcome 為 failed（P2-T13 審查修正：原實作讓 SubtestReport 覆寫 call，記成 passed）。"""
    sub = tmp_path / "sub"
    sub.mkdir()
    (sub / "test_sub.py").write_text(
        "import unittest, pytest\n"
        "pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]\n"
        "class T(unittest.TestCase):\n"
        "    def test_sub_fail(self):\n"
        "        for i in range(3):\n"
        "            with self.subTest(i=i):\n"
        "                self.assertTrue(i != 1)\n"
        "def test_plain():\n"
        "    pass\n",
        encoding="utf-8",
    )
    report_file = tmp_path / "r.json"
    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join([os.getcwd(), os.path.join(os.getcwd(), "tests")])
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "-p", "resource_report_plugin", str(sub / "test_sub.py")],
        capture_output=True,
        text=True,
        env=env,
    )
    assert res.returncode == 1, res.stdout + res.stderr
    data = json.loads(report_file.read_text(encoding="utf-8"))
    rows = {r["nodeid"].split("::")[-1]: r for r in data["results"]}
    assert rows["test_sub_fail"]["outcome"] == "failed"
    assert rows["test_plain"]["outcome"] == "passed"


@pytest.mark.process_rpc
def test_resource_report_setup_only_records_no_passed_row(tmp_path: Path) -> None:
    """--setup-only 不進入 call：不得記為 passed（P2-T13 審查修正）；l1_judge 判為 not_run。"""
    import tests.acceptance.l1_judge as l1_judge

    sub = tmp_path / "sub"
    sub.mkdir()
    (sub / "test_so.py").write_text(
        "import pytest\n"
        "pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]\n"
        "def test_one(): assert False\n"
        "def test_two(): pass\n",
        encoding="utf-8",
    )
    report_file = tmp_path / "r.json"
    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join([os.getcwd(), os.path.join(os.getcwd(), "tests")])
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "--setup-only", "-p", "resource_report_plugin", str(sub / "test_so.py")],
        capture_output=True,
        text=True,
        env=env,
    )
    assert res.returncode == 0, res.stdout + res.stderr
    data = json.loads(report_file.read_text(encoding="utf-8"))
    assert data["results"] == []
    assert len(data["collected"]) == 2
    verdict = l1_judge.judge(data, data["collected"], platform=data["platform"])
    assert verdict["verdict"] == "INSUFFICIENT"
    assert len(verdict["not_run"]) == 2


@pytest.mark.process_rpc
def test_resource_report_multi_marker_counts(tmp_path: Path) -> None:
    """同一項目帶多個資源 marker：每個資源各計一次，平台只計一次（P2-T13 審查修正）。"""
    sub = tmp_path / "sub"
    sub.mkdir()
    (sub / "test_multi.py").write_text(
        "import pytest\n"
        "pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only, pytest.mark.process_rpc]\n"
        "def test_both(): pass\n",
        encoding="utf-8",
    )
    report_file = tmp_path / "r.json"
    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join([os.getcwd(), os.path.join(os.getcwd(), "tests")])
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "-p", "resource_report_plugin", str(sub / "test_multi.py")],
        capture_output=True,
        text=True,
        env=env,
    )
    assert res.returncode == 0, res.stdout + res.stderr
    data = json.loads(report_file.read_text(encoding="utf-8"))
    assert data["resources"]["memory_only"]["passed"] == 1
    assert data["resources"]["process_rpc"]["passed"] == 1
    assert data["counts"]["core_portable"]["passed"] == 1


@pytest.mark.process_rpc
def test_resource_report_stale_removed_when_run_killed(tmp_path: Path) -> None:
    """上一次執行留下的報告在本次 sessionstart 即移除；本次被中途終止時不得留下舊的 finished:true（P2-T13 審查修正）。"""
    sub = tmp_path / "sub"
    sub.mkdir()
    (sub / "conftest.py").write_text(
        "import os\n"
        "def pytest_collection_finish(session):\n"
        "    os._exit(3)\n",
        encoding="utf-8",
    )
    (sub / "test_k.py").write_text("def test_x(): pass\n", encoding="utf-8")
    report_file = tmp_path / "r.json"
    report_file.write_text(json.dumps({"finished": True, "exit_code": 0, "stale": True}), encoding="utf-8")
    env = dict(os.environ)
    env["PYTHONPATH"] = os.pathsep.join([os.getcwd(), os.path.join(os.getcwd(), "tests")])
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "-p", "resource_report_plugin", str(sub)],
        capture_output=True,
        text=True,
        env=env,
    )
    assert res.returncode == 3, res.stdout + res.stderr
    assert not report_file.exists(), "被終止的執行不得留下舊報告"


@pytest.mark.process_rpc
def test_resource_report_argv_under_pytest_main(tmp_path: Path) -> None:
    """以 pytest.main() 啟動（Windows win-pytest.sh 的方式）時 argv 記錄 pytest 實際參數（P2-T13 審查修正）。"""
    sub = tmp_path / "sub"
    sub.mkdir()
    (sub / "conftest.py").write_text(_conftest_registering_plugin(sub), encoding="utf-8")
    (sub / "test_argv.py").write_text(
        "import pytest\npytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]\ndef test_a(): pass\n",
        encoding="utf-8",
    )
    report_file = tmp_path / "r.json"
    env = dict(os.environ)
    env["SW_RESOURCE_REPORT"] = str(report_file)
    res = subprocess.run(
        [sys.executable, "-c", "import sys, pytest; raise SystemExit(pytest.main(sys.argv[1:]))", "-q", str(sub)],
        capture_output=True,
        text=True,
        env=env,
    )
    assert res.returncode == 0, res.stdout + res.stderr
    data = json.loads(report_file.read_text(encoding="utf-8"))
    assert data["argv"][1:] == ["-q", str(sub)], data["argv"]


@pytest.mark.process_rpc
def test_windows_resource_report_records_git_provenance(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """原生 Windows pytest L1 記錄候選 HEAD 起訖及工作樹潔淨狀態。"""
    from types import SimpleNamespace
    import tests.resource_report_plugin as plugin

    repo = tmp_path / "repo"
    repo.mkdir()
    subprocess.run(["git", "init", "-q", str(repo)], check=True)
    subprocess.run(["git", "-C", str(repo), "config", "user.email", "test@example.invalid"], check=True)
    subprocess.run(["git", "-C", str(repo), "config", "user.name", "Test"], check=True)
    tracked = repo / "tracked.txt"
    tracked.write_text("baseline\n", encoding="utf-8")
    subprocess.run(["git", "-C", str(repo), "add", "tracked.txt"], check=True)
    subprocess.run(["git", "-C", str(repo), "commit", "-qm", "test fixture"], check=True)
    head = subprocess.run(["git", "-C", str(repo), "rev-parse", "HEAD"], check=True,
                          capture_output=True, text=True).stdout.strip()

    report_path = repo / "resource-report.json"
    junit_path = repo / "junit.xml"
    monkeypatch.setenv("SW_RESOURCE_REPORT", str(report_path))
    monkeypatch.setattr(plugin.rr, "effective_platform", lambda: "windows")
    config = SimpleNamespace(
        rootpath=repo,
        option=SimpleNamespace(markexpr="windows_native and windows_com", xmlpath=str(junit_path)),
        invocation_params=SimpleNamespace(args=["-q", "tests/test_native.py::test_native"]),
    )
    session = SimpleNamespace(config=config, exitstatus=0)

    plugin.pytest_sessionstart(session)
    junit_path.write_text("generated junit output\n", encoding="utf-8")
    plugin.pytest_sessionfinish(session, 0)

    report = json.loads(report_path.read_text(encoding="utf-8"))
    assert report["provenance"] == {
        "schema": "pytest-l1-provenance.v1",
        "platform": "windows",
        "git": {"head": head, "clean": True, "end": {"head": head, "clean": True}},
    }


@pytest.mark.memory_only
def test_summarize_counts_every_resource_marker() -> None:
    """summarize 對多資源列逐一計數，平台總數只計一次。"""
    import tests.resource_report as resource_report

    records = [
        {"nodeid": "a", "platform": "core_portable", "resources": ["process_rpc", "posix_pty"],
         "outcome": "passed", "is_platform_skip": False},
        {"nodeid": "b", "platform": "core_portable", "resource": "memory_only",
         "outcome": "failed", "is_platform_skip": False},
    ]
    summary = resource_report.summarize(records, ignored=[], platform="linux")
    assert summary["resources"]["process_rpc"]["passed"] == 1
    assert summary["resources"]["posix_pty"]["passed"] == 1
    assert summary["resources"]["memory_only"]["failed"] == 1
    assert summary["counts"]["core_portable"] == {"passed": 1, "failed": 1, "skipped": 0}


@pytest.mark.memory_only
def test_workflow_ci_l1_gates() -> None:
    """CI 閘門（P2-T13 審查修正）：PR 對 base 的鎖檔只增檢查、labeled 事件不重跑其餘 job、
    自架 COM job 不接受 fork PR、selftest 帶 --out、func-test 逐一執行三個 win-com 情境（--case 為完全相符 stem）。"""
    wf = yaml.safe_load(Path(".github/workflows/tests.yml").read_text(encoding="utf-8"))
    jobs = wf["jobs"]
    pytest_job = jobs["pytest"]
    # 基準是「這次測的合併提交」的第一個 parent（建立合併時的 base），不是 job 開始時才取的 origin/<base>：排隊期間
    # 別張 PR 合併並新增節點時，後者會誤報「基準已有、HEAD 已消失」（2026-12-22 PR 400）。
    lock_steps = [st for st in pytest_job["steps"] if 'regen_lock.py --check --base "HEAD^1"' in str(st.get("run", ""))]
    assert len(lock_steps) == 1, "pytest job 須含 regen_lock --check --base 步驟"
    checkout = next(st for st in pytest_job["steps"] if "actions/checkout" in str(st.get("uses", "")))
    assert checkout["with"]["fetch-depth"] == 0, "HEAD^1 需要完整歷史"
    assert "ref" not in checkout["with"], "HEAD^1 是 base 的前提是簽出 pull_request 的合併提交"
    command = str(lock_steps[0]["run"])
    assert "git rev-parse --verify --quiet 'HEAD^2'" in command, "HEAD 不是合併提交時必須失敗，不得拿錯基準"
    assert "pull_request" in str(lock_steps[0].get("if", ""))
    lock_command = str(lock_steps[0].get("run", ""))
    # OD-16／OD-17 逐名核准，加上 OD-23（2026-10-27）補授權的 36 個既有移除三元組、OD-24 的 5 筆 #[ignore] 列與 OD-68 三筆 Linux 列
    # （docs/rust-refactor/reviews/s1x-unauthorized-removals.md）；順序與 tests.yml 完全一致。
    # OD-56（rulings/p7.md P7-BO-1）僅核准 s21_core.linux 兩個舊 nodeid，由替換測試承擔。
    # OD-95 與編排者 2026-11-16 補記逐名核准 F2/F3 的 17 個 Windows nodeid。
    # OD-115（2026-11-24，擁有者）：DF-23 黑箱只在 Rust 執行，從 P7 A、Python 全套、Slice 21 Python 全套移除，保留在 P7 B。
    # 2026-12-02 編排者裁決（rc.2 修正批次）：p289 的 3 個 rust_only doctor 節點移出兩個 Python pytest-full 集合（6 筆）。
    # 2026-12-02 編排者裁決（rc.2 修正批次）：i294 登記的 18 個 cargo nodeid 少了 crate 段，改為真實 nodeid（三個 linux 集合共 54 筆舊名）。
    allowed_removals = (
        "p7_gate:contract-blackbox-p7-a:linux:tests/contract_blackbox/test_p7_invariants.py::test_release_during_login_waits_for_handle_close",
        "p7_gate:python3-m-pytest-q-tests:linux:tests/contract_blackbox/test_p7_invariants.py::test_release_during_login_waits_for_handle_close",
        "s21_gate:pytest_full:linux:tests/contract_blackbox/test_p7_invariants.py::test_release_during_login_waits_for_handle_close",
        "s0_win_pytest:windows:tests/test_cli_stderr_full_error.py::TestRunRpcStderrKeepsMessage::test_socket_error_stderr_includes_error_code_and_message",
        "s0_win_pytest:windows:tests/test_contracts_catalog.py::test_ec_passthrough_single_meta_entry",
        "s0_win_pytest:windows:tests/test_docker_l15.py::test_longrun_and_supervision_isolated",
        "s0_win_pytest:windows:tests/test_docker_l15.py::test_longrun_refuses_before_p1",
        "s0_win_pytest:windows:tests/test_docker_l15.py::test_run_l15_dry_run_labels_report",
        "s0_win_pytest:windows:tests/test_docker_l15.py::test_run_l15_dry_run_uses_sandbox_by_id",
        "s0_win_pytest:windows:tests/test_docker_l15.py::test_run_systemd_dry_run_asserts_dropin",
        "s0_win_pytest:windows:tests/test_stage0_handoff_stop.py::test_handoff_flash_races_prepare[handoff]",
        "s0_win_pytest:windows:tests/test_stage0_handoff_stop.py::test_handoff_flash_races_prepare[probe]",
        "s0_win_pytest:windows:tests/test_stage0_handoff_stop.py::test_handoff_flash_races_prepare[race]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[action_help_session]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[action_session_help_list]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[action_version]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[action_version_session]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_alias_assign_missing_alias]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_cmd_submit_missing_selector]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_cmd_submit_selector_missing_val]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_dashdash_after_group]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_dashdash_after_sub]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_dashdash_before_group]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_dashdash_lone]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_event_reset_mutex_conflict]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_event_rm_extras_after_dashdash]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_event_tail_bad_int]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_event_tail_short_bundle_missing_value]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_file_push_bad_ack_mode]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_log_tail_raw_invalid_int]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_profile_test_ambiguous_equal]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_profile_test_missing_mut]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_session_recover_bad_timeout]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_skill_bad_platform]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[err_vv_missing_group]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_event_tail_with_options]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_alias_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_alias_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_alias_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_alias_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_alias_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_alias_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_alias_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_alias_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_alias_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_benches_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_benches_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_benches_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_benches_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_benches_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_benches_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_benches_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_benches_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_benches_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_cmd_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_cmd_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_cmd_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_cmd_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_cmd_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_cmd_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_cmd_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_cmd_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_cmd_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_connect_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_connect_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_connect_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_connect_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_connect_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_connect_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_connect_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_connect_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_connect_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_daemon_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_daemon_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_daemon_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_daemon_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_daemon_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_daemon_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_daemon_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_daemon_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_daemon_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_device_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_device_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_device_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_device_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_device_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_device_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_device_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_device_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_device_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_doctor_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_doctor_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_doctor_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_doctor_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_doctor_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_doctor_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_doctor_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_doctor_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_doctor_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_event_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_event_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_event_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_event_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_event_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_event_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_event_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_event_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_event_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_file_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_file_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_file_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_file_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_file_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_file_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_file_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_file_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_file_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_log_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_log_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_log_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_log_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_log_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_log_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_log_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_log_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_log_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_mcu_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_mcu_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_mcu_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_mcu_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_mcu_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_mcu_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_mcu_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_mcu_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_mcu_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_profile_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_profile_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_profile_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_profile_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_profile_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_profile_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_profile_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_profile_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_profile_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_remote_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_remote_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_remote_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_remote_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_remote_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_remote_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_remote_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_remote_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_remote_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_service_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_service_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_service_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_service_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_service_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_service_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_service_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_service_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_service_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_session_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_session_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_session_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_session_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_session_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_session_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_session_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_session_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_session_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_setup_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_setup_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_setup_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_setup_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_setup_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_setup_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_setup_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_setup_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_setup_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_skill_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_skill_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_skill_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_skill_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_skill_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_skill_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_skill_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_skill_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_skill_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_stream_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_stream_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_stream_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_stream_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_stream_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_stream_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_stream_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_stream_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_stream_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_supervision_mode_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_supervision_mode_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_supervision_mode_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_supervision_mode_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_supervision_mode_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_supervision_mode_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_supervision_mode_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_supervision_mode_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_supervision_mode_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_wal_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_wal_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_wal_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_wal_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_wal_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_wal_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_wal_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_wal_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_grp_wal_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_root_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_root_col20]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_root_col21]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_root_col25]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_root_col30]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_root_col40]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_root_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_root_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_assign_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_assign_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_assign_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_assign_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_list_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_list_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_list_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_list_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_set_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_set_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_set_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_set_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_unassign_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_unassign_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_unassign_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_alias_unassign_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_cancel_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_cancel_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_cancel_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_cancel_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_result_tail_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_result_tail_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_result_tail_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_result_tail_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_status_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_status_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_status_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_status_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_submit_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_submit_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_submit_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_cmd_submit_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_device_attach_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_device_attach_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_device_attach_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_device_attach_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_device_list_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_device_list_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_device_list_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_device_list_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_device_release_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_device_release_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_device_release_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_device_release_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_add_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_add_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_add_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_add_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_disable_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_disable_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_disable_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_disable_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_enable_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_enable_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_enable_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_enable_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_list_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_list_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_list_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_list_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_reload_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_reload_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_reload_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_reload_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_reset_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_reset_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_reset_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_reset_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_rm_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_rm_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_rm_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_rm_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_show_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_show_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_show_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_show_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_status_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_status_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_status_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_status_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_tail_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_tail_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_tail_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_event_tail_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_file_pull_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_file_pull_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_file_pull_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_file_pull_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_file_push_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_file_push_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_file_push_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_file_push_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_log_tail_raw_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_log_tail_raw_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_log_tail_raw_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_log_tail_raw_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_log_tail_text_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_log_tail_text_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_log_tail_text_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_log_tail_text_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_mcu_patterns_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_mcu_patterns_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_mcu_patterns_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_mcu_patterns_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_mcu_status_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_mcu_status_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_mcu_status_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_mcu_status_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_profile_test_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_profile_test_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_profile_test_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_profile_test_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_activity_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_activity_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_activity_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_activity_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_attach_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_attach_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_attach_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_attach_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_bind_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_bind_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_bind_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_bind_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_clear_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_clear_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_clear_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_clear_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_console_attach_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_console_attach_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_console_attach_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_console_attach_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_console_detach_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_console_detach_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_console_detach_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_console_detach_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_console_list_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_console_list_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_console_list_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_console_list_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_close_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_close_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_close_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_close_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_open_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_open_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_open_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_open_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_send_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_send_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_send_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_send_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_status_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_status_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_status_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_interactive_status_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_list_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_list_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_list_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_list_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_log_start_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_log_start_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_log_start_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_log_start_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_log_status_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_log_status_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_log_status_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_log_status_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_log_stop_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_log_stop_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_log_stop_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_log_stop_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_pin_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_pin_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_pin_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_pin_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_recover_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_recover_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_recover_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_recover_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_self_test_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_self_test_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_self_test_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_self_test_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_unpin_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_unpin_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_unpin_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_session_unpin_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_stream_tail_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_stream_tail_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_stream_tail_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_stream_tail_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_wal_current_seq_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_wal_current_seq_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_wal_current_seq_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_wal_current_seq_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_wal_export_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_wal_export_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_wal_export_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_wal_export_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_wal_reset_col120]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_wal_reset_col60]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_wal_reset_col80]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[help_sub_wal_reset_col90]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[quirk_retries_neg_one]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[quirk_sock_abbrev]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_cli_help.py::test_help_usage_error_bytes[quirk_stream_tail_neg_seq]",
        "s1a_blackbox:windows:tests/contract_blackbox/test_bb_delegation.py::test_exec_replaces_process_and_sigterm_reaches_child",
        "s1a_cargo:linux:cargo:sw-cli::mgmt_layout::mkbundle_respects_cargo_target_dir_override",
        "s1a_cargo:linux:cargo:sw-cli::mgmt_layout::real_mkbundle_dev_output_verifies",
        "s1a_cargo:linux:cargo:sw-cli::mgmt_layout::windows_switch_running_exe_rename",
        "s1a_cargo:linux:cargo:sw-cli::mgmt_service::service_non_string_mode_date_is_typeerror_exit1_without_stdout",
        "s1a_cargo:linux:cargo:sw-cli::mgmt_service::service_non_string_mode_mixed_keys_is_typeerror_exit1_without_stdout",
        "s1a_cargo:linux:cargo:sw-cli::p4_case_placeholders::df05_daemon_locate_order",
        "s1a_cargo:linux:cargo:sw-cli::p4_case_placeholders::df07_bad_config_yaml",
        "s1a_cargo:linux:cargo:sw-cli::p4_case_placeholders::df10_system_scope_state_path",
        "s1a_cargo:linux:cargo:sw-cli::p4_case_placeholders::df12_setup_ran_field",
        "s1a_cargo:linux:cargo:sw-cli::p4_case_placeholders::df13_minicom_broker_rename",
        "s1a_cargo:linux:cargo:sw-cli::p4_case_placeholders::df16_windows_skill_copy",
        "s1a_cargo:linux:cargo:sw-cli::p4_case_placeholders::sc12_reconcile_wait_old_daemon",
        "s1a_cargo:linux:cargo:sw-cli::p4_case_placeholders::sc18_windows_ondemand_autostart",
        "s1a_cargo:linux:cargo:sw-cli::p4_case_placeholders::sc20_daemon_restart",
        "s1a_cargo:linux:cargo:sw-cli::p4_case_placeholders::sc22_supervision_mode_set",
        "s1a_cargo:linux:cargo:sw-cli::p4_case_placeholders::sc23_setup_rollback",
        "s1a_cargo:linux:cargo:sw-cli::p4_case_placeholders::sc25_release_manifest_version_pairing",
        "s1a_cargo:linux:cargo:sw-daemon::launcher::cap_windows_native__launcher_gui_subsystem",
        "s1a_cargo:linux:cargo:sw-daemon::launcher::cap_windows_native__launcher_parent_kill_kills_child",
        "s1a_cargo:linux:cargo:sw-pal::exec_delegate::cap_interactive_desktop__exec_or_wait_ctrl_c",
        "s1a_cargo:linux:cargo:sw-pal::service_ctl::cap_supervisor_runtime__systemd_hold_blocks_restart_on_failure",
        "s1a_cargo:windows:cargo:sw-cli::p4_case_placeholders::df05_daemon_locate_order",
        "s1a_cargo:windows:cargo:sw-cli::p4_case_placeholders::df07_bad_config_yaml",
        "s1a_cargo:windows:cargo:sw-cli::p4_case_placeholders::df10_system_scope_state_path",
        "s1a_cargo:windows:cargo:sw-cli::p4_case_placeholders::df12_setup_ran_field",
        "s1a_cargo:windows:cargo:sw-cli::p4_case_placeholders::df13_minicom_broker_rename",
        "s1a_cargo:windows:cargo:sw-cli::p4_case_placeholders::df16_windows_skill_copy",
        "s1a_cargo:windows:cargo:sw-cli::p4_case_placeholders::sc12_reconcile_wait_old_daemon",
        "s1a_cargo:windows:cargo:sw-cli::p4_case_placeholders::sc18_windows_ondemand_autostart",
        "s1a_cargo:windows:cargo:sw-cli::p4_case_placeholders::sc20_daemon_restart",
        "s1a_cargo:windows:cargo:sw-cli::p4_case_placeholders::sc22_supervision_mode_set",
        "s1a_cargo:windows:cargo:sw-cli::p4_case_placeholders::sc23_setup_rollback",
        "s1a_cargo:windows:cargo:sw-cli::p4_case_placeholders::sc25_release_manifest_version_pairing",
        "s1a_cargo:windows:cargo:sw-pal::fs_lock::atomic_write_uses_expected_modes_and_removes_failed_temp_files",
        "s1a_cargo:windows:cargo:sw-pal::fs_lock::copy_preserving_and_copy_tree_accept_readonly_files",
        "s1a_cargo:windows:cargo:sw-pal::fs_lock::copy_tree_follows_source_file_symlinks_and_rejects_existing_destination",
        "s1a_cargo:windows:cargo:sw-pal::fs_lock::realfs_copy_tree_matches_native_destination_and_symlink_contract",
        "s1a_cargo:windows:cargo:sw-pal::fs_read::exists_follows_symlinks_like_os_path_exists",
        "s1a_cargo:windows:cargo:sw-pal::osstr::invalid_bytes_become_surrogateescape_code_points",
        "s1a_cargo:windows:cargo:sw-pal::osstr::join_restores_original_bytes_exactly",
        "s1a_cargo:windows:cargo:sw-pal::osstr::valid_utf8_is_single_text_piece",
        "s1a_cargo:windows:cargo:sw-pal::proc_scan::identity_alive_detects_pid_reuse",
        "s1a_cargo:windows:cargo:sw-pal::proc_scan::incomplete_proc_stat_is_conservatively_alive",
        "s1a_cargo:windows:cargo:sw-pal::proc_scan::missing_proc_stat_is_not_alive",
        "s1a_cargo:windows:cargo:sw-pal::proc_scan::pid_alive_self_true_and_reaped_false",
        "s1a_cargo:windows:cargo:sw-pal::proc_scan::pid_and_identity_alive_handle_non_utf8_comm_and_matching_ticks",
        "s1a_cargo:windows:cargo:sw-pal::proc_scan::posix_tty_holder_scan_reports_matching_pid_and_ok_status",
        "s1a_cargo:windows:cargo:sw-pal::proc_scan::posix_tty_holder_scan_reports_permission_status",
        "s1a_cargo:windows:cargo:sw-pal::proc_scan::posix_tty_holder_scan_reports_unknown_on_unreadable_fd_tree",
        "s1a_cargo:windows:cargo:sw-pal::proc_scan::unreadable_proc_stat_is_conservatively_alive",
        "s1a_cargo:windows:cargo:sw-pal::process_ctl::call_foreground_returns_negative_signal_status",
        "s1a_cargo:windows:cargo:sw-pal::process_ctl::poll_treats_echild_as_exited_when_sigchld_is_ignored",
        "s1a_cargo:windows:cargo:sw-pal::process_ctl::spawn_daemon_closes_inherited_non_cloexec_fds_in_both_modes",
        "s1a_cargo:windows:cargo:sw-pal::process_ctl::spawn_daemon_detached_new_session",
        "s1a_cargo:windows:cargo:sw-pal::process_ctl::spawn_daemon_poll_preserves_signal_exit_status",
        "s1a_cargo:windows:cargo:sw-pal::process_tunnel::posix_alive_is_false_after_child_exits",
        "s1a_cargo:windows:cargo:sw-pal::process_tunnel::posix_alive_is_true_for_a_running_child",
        "s1a_cargo:windows:cargo:sw-pal::process_tunnel::posix_rejects_invalid_pid_and_process_group_values",
        "s1a_cargo:windows:cargo:sw-pal::process_tunnel::posix_spawn_detached_does_not_inherit_non_cloexec_parent_fds",
        "s1a_cargo:windows:cargo:sw-pal::process_tunnel::posix_spawn_detached_reports_missing_and_non_executable_programs",
        "s1a_cargo:windows:cargo:sw-pal::process_tunnel::posix_terminate_escalates_and_waits_for_term_ignoring_group",
        "s1a_cargo:windows:cargo:sw-pal::process_tunnel::posix_terminate_kills_whole_group_including_grandchild",
        "s1a_cargo:windows:cargo:sw-pal::process_tunnel::spawn_detached_no_pipes_stdout_to_log",
        "s1a_cargo:windows:cargo:sw-pal::registry_view::registry_view_posix_unsupported",
        "s1a_cargo:windows:cargo:sw-pal::rpc_client_conformance::unix_enoent_matches_python_message",
        "s1a_cargo:windows:cargo:sw-pal::rpc_client_conformance::unix_fixture_rows_match_python",
        "s1a_cargo:windows:cargo:sw-pal::rpc_client_conformance::unix_len_107_vs_108",
        "s1a_cargo:windows:cargo:sw-pal::rpc_client_conformance::unix_path_too_long_has_no_errno",
        "s1a_cargo:windows:cargo:sw-pal::sw_pal::fs_ops::posix::tests::atomic_write_temp_file_is_close_on_exec",
        "s1a_cargo:windows:cargo:sw-pal::sw_pal::rpc_transport::posix::review_regression_tests::clamped_poll_timeout_does_not_finish_a_later_deadline",
        "s1a_cargo:windows:cargo:sw-pal::sw_pal::rpc_transport::posix::review_regression_tests::expired_send_deadline_returns_timeout",
        "s1a_cargo:windows:cargo:sw-pal::sw_pal::rpc_transport::posix::review_regression_tests::only_einprogress_is_treated_as_pending_connect",
        "s1a_cargo:windows:cargo:sw-pal::sw_pal::sysenv::posix::tests::merged_runner_preserves_stdout_and_stderr_write_order",
        "s1a_cargo:windows:cargo:sw-pal::sw_pal::sysenv::posix::tests::retry_buffer_grows_after_erange",
        "s1a_cargo:windows:cargo:sw-pal::sw_pal::sysenv::posix::tests::retry_buffer_stops_at_one_megabyte",
        "s1a_cargo:windows:cargo:sw-pal::sysenv::realpath_resolves_symlinks",
        "s1a_cargo:windows:cargo:sw-pal::sysenv::vars_survive_non_utf8_values",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::has_systemd_false_when_dir_absent",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::run_invalid_utf8_error_spans_match_python_goldens",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::run_invalid_utf8_is_decode_error_like_python",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::run_raw_preserves_nul_bytes_and_crlf",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::run_raw_replaces_env",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::run_timeout_covers_pipe_drain_after_parent_exit",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::run_timeout_covers_pipe_drain_after_parent_is_killed",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::run_universal_newlines_matches_python_golden",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::user_identity_posix_prefers_user_env",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::which_all_dedups_in_path_order",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::which_all_keeps_distinct_candidate_strings",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::which_all_skips_non_executable_posix",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::which_treats_empty_path_entries_as_current_directory",
        "s1a_cargo:windows:cargo:sw-pal::sysenv_mgmt::which_uses_default_path_when_path_is_unset",
        "s1a_delegation:windows:tests/contract_blackbox/test_bb_delegation.py::test_exec_replaces_process_and_sigterm_reaches_child",
        "s1b_cargo:linux:cargo:sw-cli::mgmt_layout::mkbundle_respects_cargo_target_dir_override",
        "s1b_cargo:linux:cargo:sw-cli::mgmt_layout::real_mkbundle_dev_output_verifies",
        "s1b_cargo:linux:cargo:sw-cli::mgmt_layout::windows_switch_running_exe_rename",
        "s1b_cargo:linux:cargo:sw-cli::mgmt_service::service_non_string_mode_date_is_typeerror_exit1_without_stdout",
        "s1b_cargo:linux:cargo:sw-cli::mgmt_service::service_non_string_mode_mixed_keys_is_typeerror_exit1_without_stdout",
        "s1b_cargo:linux:cargo:sw-cli::p4_case_placeholders::df05_daemon_locate_order",
        "s1b_cargo:linux:cargo:sw-cli::p4_case_placeholders::df07_bad_config_yaml",
        "s1b_cargo:linux:cargo:sw-cli::p4_case_placeholders::df10_system_scope_state_path",
        "s1b_cargo:linux:cargo:sw-cli::p4_case_placeholders::df12_setup_ran_field",
        "s1b_cargo:linux:cargo:sw-cli::p4_case_placeholders::df13_minicom_broker_rename",
        "s1b_cargo:linux:cargo:sw-cli::p4_case_placeholders::df16_windows_skill_copy",
        "s1b_cargo:linux:cargo:sw-cli::p4_case_placeholders::sc12_reconcile_wait_old_daemon",
        "s1b_cargo:linux:cargo:sw-cli::p4_case_placeholders::sc18_windows_ondemand_autostart",
        "s1b_cargo:linux:cargo:sw-cli::p4_case_placeholders::sc20_daemon_restart",
        "s1b_cargo:linux:cargo:sw-cli::p4_case_placeholders::sc22_supervision_mode_set",
        "s1b_cargo:linux:cargo:sw-cli::p4_case_placeholders::sc23_setup_rollback",
        "s1b_cargo:linux:cargo:sw-cli::p4_case_placeholders::sc25_release_manifest_version_pairing",
        "s1b_cargo:linux:cargo:sw-daemon::launcher::cap_windows_native__launcher_gui_subsystem",
        "s1b_cargo:linux:cargo:sw-daemon::launcher::cap_windows_native__launcher_parent_kill_kills_child",
        "s1b_cargo:linux:cargo:sw-pal::exec_delegate::cap_interactive_desktop__exec_or_wait_ctrl_c",
        "s1b_cargo:linux:cargo:sw-pal::service_ctl::cap_supervisor_runtime__systemd_hold_blocks_restart_on_failure",
        "s1b_cargo:windows:cargo:sw-cli::mgmt_layout::mkbundle_respects_cargo_target_dir_override",
        "s1b_cargo:windows:cargo:sw-cli::mgmt_layout::real_mkbundle_dev_output_verifies",
        "s1b_cargo:windows:cargo:sw-cli::mgmt_layout::windows_switch_running_exe_rename",
        "s1b_cargo:windows:cargo:sw-pal::exec_delegate::cap_interactive_desktop__exec_or_wait_ctrl_c",
        "s1b_cargo:windows:cargo:sw-pal::exec_delegate::exec_or_wait_tree_delegate_entry",
        "s1b_cargo:windows:cargo:sw-pal::exec_delegate::exec_or_wait_tree_grandchild_entry",
        "s1b_cargo:windows:cargo:sw-pal::exec_delegate::exec_or_wait_tree_launcher_entry",
        "s1b_cargo:windows:cargo:sw-pal::service_ctl::cap_supervisor_runtime__windows_task_roundtrip",
        "s21_gate:cap_windows_native:linux:cargo:sw-daemon::launcher::cap_windows_native__launcher_gui_subsystem",
        "s21_gate:cap_windows_native:linux:cargo:sw-daemon::launcher::cap_windows_native__launcher_parent_kill_kills_child",
        "s21_gate:cap_interactive_desktop:linux:cargo:sw-pal::exec_delegate::cap_interactive_desktop__exec_or_wait_ctrl_c",
        "s21_core:linux:cargo:sw-core::login_quiet::unsupported_profile_no_auto_tx",
        "s21_core:linux:cargo:sw-core::session_manager::detect_skips_passthrough_console_unlock_and_unsupported",
        "s21_core:windows:cargo:sw-daemon::daemon_process::daemon_stop_during_force_recover_with_client_gone",
        "s21_core:windows:cargo:sw-daemon::daemon_process::daemon_stop_from_second_connection_during_force_recover",
        "s21_core:windows:cargo:sw-daemon::daemon_process::real_sigterm_to_started_daemon_exits_0_after_flush",
        "s21_core:windows:cargo:sw-daemon::daemon_process::shutdown_releases_tty_before_exit",
        "s21_core:windows:cargo:sw-daemon::daemon_process::wal_dir_readonly_at_start_blocks_login_probe",
        "s21_core:windows:cargo:sw-daemon::daemon_process::wal_fault_after_ready_splits_agent_and_auto_tx",
        "s21_core:windows:cargo:sw-daemon::daemon_process::non_root_holder_scan_permission_does_not_block_open",
        "s21_core:windows:cargo:sw-daemon::daemon_process::release_kill_hook_env_isolated_only",
        "s21_core:windows:cargo:sw-daemon::daemon_process::release_pause_hook_env_isolated_only",
        "s21_core:windows:cargo:sw-daemon::daemon_process::sigterm_sigint_orderly_stop",
        "s21_core:windows:cargo:sw-daemon::daemon_process::unwritable_state_dir_startup_save_exits_1_before_attach",
        "s21_core:windows:cargo:sw-daemon::daemon_process::endpoint_written_after_bind",
        "s21_core:windows:cargo:sw-daemon::restart_after_commit::kill_before_commit_restores_previous_state",
        "s21_core:windows:cargo:sw-daemon::restart_after_commit::kill_between_commit_and_reply_keeps_released_after_restart",
        "s21_core:windows:cargo:sw-daemon::handoff_stop::handoff_drain_window_background_triggers_zero_tx",
        "s21_core:windows:cargo:sw-daemon::handoff_stop::handoff_then_successor_never_double_held",
        "s21_core:windows:cargo:sw-daemon::shutdown_order::second_sigterm_real_signal_exits_0",
        "p7_gate:python3-m-pytest-q-tests:linux:tests/contract_blackbox/test_cli_mgmt_doctor.py::test_doctor_profile_template_fields_exact_payload",
        "p7_gate:python3-m-pytest-q-tests:linux:tests/contract_blackbox/test_cli_mgmt_doctor.py::test_doctor_profile_template_fields_invalid_yaml",
        "p7_gate:python3-m-pytest-q-tests:linux:tests/contract_blackbox/test_cli_mgmt_doctor.py::test_doctor_profile_template_fields_not_materialized",
        "s21_gate:pytest_full:linux:tests/contract_blackbox/test_cli_mgmt_doctor.py::test_doctor_profile_template_fields_exact_payload",
        "s21_gate:pytest_full:linux:tests/contract_blackbox/test_cli_mgmt_doctor.py::test_doctor_profile_template_fields_invalid_yaml",
        "s21_gate:pytest_full:linux:tests/contract_blackbox/test_cli_mgmt_doctor.py::test_doctor_profile_template_fields_not_materialized",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::command_completion::tests::complete_echo_and_prefix_prompt_share_snapshot",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::command_completion::tests::echo_boundary_preserves_command_like_output_lines",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::command_completion::tests::i294_end_anchored_prompt_prefix_keeps_echo_stdout_boundary",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::command_completion::tests::i294_long_rx_echo_search_is_bounded",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::command_completion::tests::i294_r8_ambiguous_fold_search_has_linear_work_bound",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::command_completion::tests::i294_r8_snapshot_evaluator_that_finishes_after_deadline_is_timed_out",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::command_completion::tests::i294_r9_direct_echo_search_has_linear_work_bound",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::command_completion::tests::no_echo_human_tx_is_uncertain_but_clean_no_echo_tail_prompt_completes",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::command_completion::tests::raw_half_line_is_not_accepted_as_clean_echo",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::command_completion::tests::wrap_evidence_uses_the_surviving_source_after_backspace",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::command_completion::tests::wrapped_echo_matching_handles_whitespace_ambiguities",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::human_console::human_tx::tests::i294_r12_pump_full_and_writer_channel_closed_drop_guards",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::tx_writer::observed_tx_submit_tests::command_boundary_retries_after_would_block",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::tx_writer::observed_tx_submit_tests::human_tx_observation_tracks_only_accepted_segments",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::tx_writer::observed_tx_submit_tests::i294_r8_os_accepted_before_deadline_is_pending_until_observer_registration",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::tx_writer::observed_tx_submit_tests::i294_r8_submit_started_after_timeout_is_not_in_deadline_snapshot",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-core::uart_bridge::r15_tests::i294_r15_blocked_human_enqueue_does_not_hold_rescue_gate",
        "p7_gate:cargo-test-workspace:linux:cargo:sw-proto::pycompat::tests::clean_text_with_source_ranges_matches_text_and_byte_ranges_systematically",
        "s21_core:linux:cargo:sw-core::command_completion::tests::complete_echo_and_prefix_prompt_share_snapshot",
        "s21_core:linux:cargo:sw-core::command_completion::tests::echo_boundary_preserves_command_like_output_lines",
        "s21_core:linux:cargo:sw-core::command_completion::tests::i294_end_anchored_prompt_prefix_keeps_echo_stdout_boundary",
        "s21_core:linux:cargo:sw-core::command_completion::tests::i294_long_rx_echo_search_is_bounded",
        "s21_core:linux:cargo:sw-core::command_completion::tests::i294_r8_ambiguous_fold_search_has_linear_work_bound",
        "s21_core:linux:cargo:sw-core::command_completion::tests::i294_r8_snapshot_evaluator_that_finishes_after_deadline_is_timed_out",
        "s21_core:linux:cargo:sw-core::command_completion::tests::i294_r9_direct_echo_search_has_linear_work_bound",
        "s21_core:linux:cargo:sw-core::command_completion::tests::no_echo_human_tx_is_uncertain_but_clean_no_echo_tail_prompt_completes",
        "s21_core:linux:cargo:sw-core::command_completion::tests::raw_half_line_is_not_accepted_as_clean_echo",
        "s21_core:linux:cargo:sw-core::command_completion::tests::wrap_evidence_uses_the_surviving_source_after_backspace",
        "s21_core:linux:cargo:sw-core::command_completion::tests::wrapped_echo_matching_handles_whitespace_ambiguities",
        "s21_core:linux:cargo:sw-core::human_console::human_tx::tests::i294_r12_pump_full_and_writer_channel_closed_drop_guards",
        "s21_core:linux:cargo:sw-core::tx_writer::observed_tx_submit_tests::command_boundary_retries_after_would_block",
        "s21_core:linux:cargo:sw-core::tx_writer::observed_tx_submit_tests::human_tx_observation_tracks_only_accepted_segments",
        "s21_core:linux:cargo:sw-core::tx_writer::observed_tx_submit_tests::i294_r8_os_accepted_before_deadline_is_pending_until_observer_registration",
        "s21_core:linux:cargo:sw-core::tx_writer::observed_tx_submit_tests::i294_r8_submit_started_after_timeout_is_not_in_deadline_snapshot",
        "s21_core:linux:cargo:sw-core::uart_bridge::r15_tests::i294_r15_blocked_human_enqueue_does_not_hold_rescue_gate",
        "s21_core:linux:cargo:sw-proto::pycompat::tests::clean_text_with_source_ranges_matches_text_and_byte_ranges_systematically",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::command_completion::tests::complete_echo_and_prefix_prompt_share_snapshot",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::command_completion::tests::echo_boundary_preserves_command_like_output_lines",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::command_completion::tests::i294_end_anchored_prompt_prefix_keeps_echo_stdout_boundary",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::command_completion::tests::i294_long_rx_echo_search_is_bounded",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::command_completion::tests::i294_r8_ambiguous_fold_search_has_linear_work_bound",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::command_completion::tests::i294_r8_snapshot_evaluator_that_finishes_after_deadline_is_timed_out",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::command_completion::tests::i294_r9_direct_echo_search_has_linear_work_bound",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::command_completion::tests::no_echo_human_tx_is_uncertain_but_clean_no_echo_tail_prompt_completes",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::command_completion::tests::raw_half_line_is_not_accepted_as_clean_echo",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::command_completion::tests::wrap_evidence_uses_the_surviving_source_after_backspace",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::command_completion::tests::wrapped_echo_matching_handles_whitespace_ambiguities",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::human_console::human_tx::tests::i294_r12_pump_full_and_writer_channel_closed_drop_guards",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::tx_writer::observed_tx_submit_tests::command_boundary_retries_after_would_block",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::tx_writer::observed_tx_submit_tests::human_tx_observation_tracks_only_accepted_segments",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::tx_writer::observed_tx_submit_tests::i294_r8_os_accepted_before_deadline_is_pending_until_observer_registration",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::tx_writer::observed_tx_submit_tests::i294_r8_submit_started_after_timeout_is_not_in_deadline_snapshot",
        "s22_gate:cargo_workspace:linux:cargo:sw-core::uart_bridge::r15_tests::i294_r15_blocked_human_enqueue_does_not_hold_rescue_gate",
        "s22_gate:cargo_workspace:linux:cargo:sw-proto::pycompat::tests::clean_text_with_source_ranges_matches_text_and_byte_ranges_systematically",
    )
    for nodeid in allowed_removals:
        assert nodeid in lock_command, f"L1 擁有者裁決清單缺少 {nodeid}"
    lock_tokens = shlex.split(lock_command)
    allow_index = lock_tokens.index("--allow-removal")
    assert tuple(lock_tokens[allow_index + 1 :]) == allowed_removals
    for name in ("pytest-shard", "pytest", "pytest-re2-shard", "pytest-re2", "bridge-tools", "bridge-tools-windows", "pytest-windows-shard", "pytest-windows"):
        assert "labeled" in str(jobs[name].get("if", "")), f"{name} 須排除 labeled 事件"
    com = jobs["windows-com-selfhosted"]
    assert "head.repo.full_name == github.repository" in str(com.get("if", ""))
    com_text = yaml.dump(com["steps"])
    assert "uart-stdio-bridge selftest" in com_text and "--out" in com_text
    assert "--transport-mode virtual_com0com" in com_text
    for case in ("win-com-txrx-bridge", "win-com-open-exclusive", "win-com-cancel-close"):
        assert case in com_text, f"windows-com-selfhosted 須執行 {case}"
    assert '--case "win-com-*"' not in com_text  # --case 為完全相符的 stem，不支援 glob
    pw_text = yaml.dump(jobs["pytest-windows-shard"]["steps"])
    assert "--junitxml" in pw_text


@pytest.mark.memory_only
def test_win_pytest_does_not_add_ineffective_safe_directory() -> None:
    script = Path("scripts/stage0/win-pytest.sh").read_text(encoding="utf-8")
    assert "config --local --add safe.directory" not in script


@pytest.mark.memory_only
def test_od23_removal_triples_are_all_approved_in_ci() -> None:
    """OD-23：稽核清單所列 36 個既有移除三元組必須逐名出現在 CI 的 --allow-removal 清單中。"""
    import re

    doc = Path("docs/rust-refactor/reviews/s1x-unauthorized-removals.md").read_text(encoding="utf-8")
    triples = list(dict.fromkeys(re.findall(r"^\| `([a-z0-9_]+:(?:linux|windows):[^`]+)` \|", doc, re.MULTILINE)))
    assert len(triples) == 36, triples
    assert "RESOLVED（OD-23" in doc
    wf = yaml.safe_load(Path(".github/workflows/tests.yml").read_text(encoding="utf-8"))
    lock_steps = [
        st for st in wf["jobs"]["pytest"]["steps"]
        if "regen_lock.py --check --base" in str(st.get("run", ""))
    ]
    assert len(lock_steps) == 1
    tokens = shlex.split(str(lock_steps[0]["run"]))
    allowed = tokens[tokens.index("--allow-removal") + 1:]
    missing = [triple for triple in triples if triple not in allowed]
    assert not missing, missing
    decisions = Path("docs/rust-refactor/owner-decisions-2026-10-15.md").read_text(encoding="utf-8")
    assert "| OD-23 | **S1X 凍結鎖既有 36 筆移除補授權**" in decisions


@pytest.mark.memory_only
def test_od24_ignored_removal_triples_are_approved_in_ci() -> None:
    """OD-24：s1b_cargo 的 5 筆 #[ignore] 列移除三元組必須逐名出現在 OD-24 列與 CI 的 --allow-removal 清單中。"""
    triples = (
        "s1b_cargo:linux:cargo:sw-cli::mgmt_layout::mkbundle_respects_cargo_target_dir_override",
        "s1b_cargo:windows:cargo:sw-cli::mgmt_layout::mkbundle_respects_cargo_target_dir_override",
        "s1b_cargo:windows:cargo:sw-pal::exec_delegate::exec_or_wait_tree_delegate_entry",
        "s1b_cargo:windows:cargo:sw-pal::exec_delegate::exec_or_wait_tree_grandchild_entry",
        "s1b_cargo:windows:cargo:sw-pal::exec_delegate::exec_or_wait_tree_launcher_entry",
    )
    wf = yaml.safe_load(Path(".github/workflows/tests.yml").read_text(encoding="utf-8"))
    lock_steps = [
        st for st in wf["jobs"]["pytest"]["steps"]
        if "regen_lock.py --check --base" in str(st.get("run", ""))
    ]
    assert len(lock_steps) == 1
    tokens = shlex.split(str(lock_steps[0]["run"]))
    allowed = tokens[tokens.index("--allow-removal") + 1:]
    assert not [triple for triple in triples if triple not in allowed]
    decisions = Path("docs/rust-refactor/owner-decisions-2026-10-15.md").read_text(encoding="utf-8")
    od24 = next(line for line in decisions.splitlines() if line.startswith("| OD-24 |"))
    assert not [triple for triple in triples if f"`{triple}`" not in od24]
    addenda = Path("docs/rust-refactor/owner-decisions-addenda.md").read_text(encoding="utf-8")
    pending = next(line for line in addenda.splitlines() if line.startswith("| PENDING-OD-S1X-L1-IGNORED-READD |"))
    assert "RESOLVED（OD-24" in pending


@pytest.mark.memory_only
def test_od68_removal_triples_are_approved_in_ci() -> None:
    """OD-68／OD-95：核准的 L1 移除三元組須逐名列入 CI 參數。"""
    triples = (
        "s21_gate:cap_windows_native:linux:cargo:sw-daemon::launcher::cap_windows_native__launcher_gui_subsystem",
        "s21_gate:cap_windows_native:linux:cargo:sw-daemon::launcher::cap_windows_native__launcher_parent_kill_kills_child",
        "s21_gate:cap_interactive_desktop:linux:cargo:sw-pal::exec_delegate::cap_interactive_desktop__exec_or_wait_ctrl_c",
    )
    workflow_text = Path(".github/workflows/tests.yml").read_text(encoding="utf-8")
    wf = yaml.safe_load(workflow_text)
    lock_steps = [
        st for st in wf["jobs"]["pytest"]["steps"]
        if "regen_lock.py --check --base" in str(st.get("run", ""))
    ]
    assert len(lock_steps) == 1
    tokens = shlex.split(str(lock_steps[0]["run"]))
    allowed = tokens[tokens.index("--allow-removal") + 1:]
    missing = [triple for triple in triples if triple not in allowed]
    assert not missing, missing
    od95 = (
        "s21_core:windows:cargo:sw-daemon::daemon_process::daemon_stop_during_force_recover_with_client_gone",
        "s21_core:windows:cargo:sw-daemon::daemon_process::daemon_stop_from_second_connection_during_force_recover",
        "s21_core:windows:cargo:sw-daemon::daemon_process::real_sigterm_to_started_daemon_exits_0_after_flush",
        "s21_core:windows:cargo:sw-daemon::daemon_process::shutdown_releases_tty_before_exit",
        "s21_core:windows:cargo:sw-daemon::daemon_process::wal_dir_readonly_at_start_blocks_login_probe",
        "s21_core:windows:cargo:sw-daemon::daemon_process::wal_fault_after_ready_splits_agent_and_auto_tx",
        "s21_core:windows:cargo:sw-daemon::daemon_process::non_root_holder_scan_permission_does_not_block_open",
        "s21_core:windows:cargo:sw-daemon::daemon_process::release_kill_hook_env_isolated_only",
        "s21_core:windows:cargo:sw-daemon::daemon_process::release_pause_hook_env_isolated_only",
        "s21_core:windows:cargo:sw-daemon::daemon_process::sigterm_sigint_orderly_stop",
        "s21_core:windows:cargo:sw-daemon::daemon_process::unwritable_state_dir_startup_save_exits_1_before_attach",
        "s21_core:windows:cargo:sw-daemon::daemon_process::endpoint_written_after_bind",
        "s21_core:windows:cargo:sw-daemon::restart_after_commit::kill_before_commit_restores_previous_state",
        "s21_core:windows:cargo:sw-daemon::restart_after_commit::kill_between_commit_and_reply_keeps_released_after_restart",
        "s21_core:windows:cargo:sw-daemon::handoff_stop::handoff_drain_window_background_triggers_zero_tx",
        "s21_core:windows:cargo:sw-daemon::handoff_stop::handoff_then_successor_never_double_held",
        "s21_core:windows:cargo:sw-daemon::shutdown_order::second_sigterm_real_signal_exits_0",
    )
    assert "OD-95（2026-11-15）" in workflow_text
    assert not [triple for triple in od95 if triple not in allowed]
    sets = json.loads(Path("tests/acceptance/l1_required.lock.json").read_text(encoding="utf-8"))["sets"]
    # OD-55（Windows 原生收集後）：承擔列自 s21_core.windows 移入同能力的 windows 能力集合（selector `--ignored cap_<cap>__`）。
    carried = {
        "cargo:sw-daemon::launcher::cap_windows_native__launcher_gui_subsystem": "s21_gate:cap_windows_native",
        "cargo:sw-daemon::launcher::cap_windows_native__launcher_parent_kill_kills_child": "s21_gate:cap_windows_native",
        "cargo:sw-pal::exec_delegate::cap_interactive_desktop__exec_or_wait_ctrl_c": "s21_gate:cap_interactive_desktop",
    }
    assert not [nodeid for nodeid, set_id in carried.items()
                if nodeid not in sets.get(set_id, {}).get("windows", {}).get("nodeids", [])]
