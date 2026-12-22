"""黑箱契約 harness 的 pytest 設定。

提供獨立執行（--confcutdir）與完整 suite 共存之設定：
- 註冊黑箱非平台 marker 與標準平台／資源 marker
- 動態載入 L1 報告 plugin（不經 tests 套件 import，避免污染 sys.modules）
- 提供 env、stubd、py_daemon、faketarget 等 fixtures
- 系統 config 穿透隔離防護（_no_system_config）
- 受測 artifact 身分交叉檢查（_artifact_identity）
- 獨立執行時保證無產品碼 import（pytest_sessionfinish 斷言）
"""
from __future__ import annotations

import json
import os
import sys
from pathlib import Path

import pytest

# P4-T1 管理面夾具：獨立執行（--confcutdir）時不經根 conftest，故於本檔載入。
from mgmt_fixtures import (  # noqa: E402,F401
    live_daemon,
    mgmt_bundle,
    no_delegation,
    stub_log,
    stub_path,
)
# P8 Task 0 黑箱共用 fixture（sw_env／shell_target／fake_mcu／throwaway_daemon）。
# 非頂層 conftest 不得定義 `pytest_plugins`（完整 suite 由根 conftest 起算時 pytest 直接報錯），故與上方相同以 import 載入。
from p8_fixtures import (  # noqa: E402,F401
    fake_mcu,
    shell_target,
    sw_env,
    throwaway_daemon,
)
from bb_harness import (  # noqa: E402
    ISOLATED_ROOTS,
    ab_label,
    is_rust,
    snapshot_systemd_user_unit,
    stage3_side,
)  # isolated_env 登記的隔離根與 session 防線
import config_digest as _config_digest  # noqa: E402

# 只有 gate runner 指定結果目錄時才載入契約覆蓋 plugin；不新增 marker 或改變一般測試行為。
# 以具名 plugin 註冊（見 pytest_configure）：子目錄 conftest 的 hook 只看得到本目錄測項，
# 根 conftest 若已載入則重用同一 module 物件（P8X-24c6b39-6）。
# plugin 載入時會清除覆蓋環境變數（防巢狀 pytest 汙染），故先以 sys.modules 判斷根 conftest 是否已載入。
_coverage_module = sys.modules.get("sw_contract_coverage_plugin")
if _coverage_module is None and os.environ.get("SERIALWRAP_COVERAGE_RUN_DIR"):
    import importlib.util

    _coverage_path = Path(__file__).with_name("coverage_plugin.py")
    _coverage_spec = importlib.util.spec_from_file_location("sw_contract_coverage_plugin", _coverage_path)
    if not (_coverage_spec and _coverage_spec.loader):
        raise pytest.UsageError(f"無法載入契約覆蓋 plugin：{_coverage_path}")
    _coverage_module = importlib.util.module_from_spec(_coverage_spec)
    sys.modules["sw_contract_coverage_plugin"] = _coverage_module
    _coverage_spec.loader.exec_module(_coverage_module)

_RUST_SESSION: bool | None = None
_USER_UNIT_PATH: Path | None = None
_USER_UNIT_START: tuple[bool, int | None, str | None] | None = None
_USER_UNIT_START_ERROR: str | None = None

_STANDARD_MARKERS = {
    "core_portable": "Linux 與 Windows 都必跑；禁止以平台原因 SKIP；不得宣稱測到原生 UART",
    "posix_only": "只在 POSIX 執行（PTY、POSIX 鎖、/proc、/dev/ttyMCU、AF_UNIX）",
    "windows_native": "只在原生 Windows 執行（檔案分享旗標、鎖、行程、排程器、原生裝置介面）",
    "memory_only": "只用行程內物件與暫存檔；不開 socket、子行程、PTY 或裝置",
    "process_rpc": "會啟動子行程或開真實 socket／RPC server",
    "posix_pty": "會開 POSIX PTY pair",
    "windows_com": "以原生 Windows serial backend 真正開啟 COM 裝置（socket 或記憶體 stream 不算）",
    "physical_uart": "需要實體 USB-UART 與 DUT",
    "supervisor_runtime": "需要真正運作中的 systemd／Task Scheduler／Windows service",
    "interactive_desktop": "需要登入中的桌面或終端多工器（tmux 等）",
}

_BLACKBOX_MARKERS = {
    "rust_only": "僅 Rust 輪執行；is_rust() 為假（Stage 3：本側為 baseline）時 skip（原因 rust-only contract）",
    "rust_daemon_only": "需要 Rust daemon artifact；Stage 1B 或 Stage 3 本側為 Python daemon 時，收集階段精確 deselect",
    "needs_py_daemon": "需要 Python daemon 基線；Stage 3 本側為 Rust daemon 時 skip",
    "needs_delegation": "Rust 輪需要 Task 16 委派（Task 14 以 -m 'not needs_delegation' 排除）",
    "case": "P4 驗收案例綁定（對應 tests/acceptance/p4_case_map.yaml）",
    "pidns_rig": "自啟 daemon 並呼叫 CLI daemon start／restart／update／supervision 的 Linux rig；整段於獨立 pid namespace 重跑",
}


def pytest_configure(config: pytest.Config) -> None:
    if _coverage_module is not None:
        _coverage_module.register(config)
    for name, desc in _BLACKBOX_MARKERS.items():
        config.addinivalue_line("markers", f"{name}: {desc}")
    for name, desc in _STANDARD_MARKERS.items():
        config.addinivalue_line("markers", f"{name}: {desc}")

    # L1 報告 plugin：不經 tests 套件 import，直接從路徑載入。
    # 重用已載入的 sys.modules["resource_report_plugin"]（根 conftest 的 import 或先前的載入）：
    # 另載一份副本會讓 deployed_content 的 env 快照（根 conftest 於清除 env 前擷取）留在別的 module 物件，
    # 註冊的副本 _ENV_SNAPSHOT 為 None 且 env 已被清除，報告 deployed_content 恆為 null（B 輪 L1 證據失效）。
    if not config.pluginmanager.has_plugin("sw_resource_report"):
        rpt_env = os.environ.get("SW_RESOURCE_REPORT")
        if rpt_env:
            mod = sys.modules.get("resource_report_plugin")
            if mod is None:
                plugin_path = Path(__file__).resolve().parent.parent / "resource_report_plugin.py"
                if not plugin_path.exists():
                    raise pytest.UsageError(f"SW_RESOURCE_REPORT 已指定但缺少 plugin: {plugin_path}")
                import importlib.util
                spec = importlib.util.spec_from_file_location("resource_report_plugin", plugin_path)
                if not (spec and spec.loader):
                    raise pytest.UsageError(f"無法載入 plugin spec: {plugin_path}")
                mod = importlib.util.module_from_spec(spec)
                sys.modules["resource_report_plugin"] = mod
                spec.loader.exec_module(mod)
                # 獨立執行（無根 conftest）時 env 尚未被清除，於此擷取 deployed_content 所需的 CLI／daemon 變數
                mod.capture_deployed_env(os.environ)
            config.pluginmanager.register(mod, "sw_resource_report")


def pytest_sessionstart(session: pytest.Session) -> None:
    """在任何案例 fixture 改 env 前固定並擷取 Rust 輪的 user unit。"""
    global _RUST_SESSION, _USER_UNIT_PATH, _USER_UNIT_START, _USER_UNIT_START_ERROR
    try:
        _RUST_SESSION = is_rust()
    except Exception as exc:
        _RUST_SESSION = True
        _USER_UNIT_START_ERROR = f"無法判定 Rust artifact：{type(exc).__name__}: {exc}"
        return
    if not _RUST_SESSION:
        return

    try:
        _USER_UNIT_PATH = Path.home() / ".config" / "systemd" / "user" / "serialwrap.service"
        _USER_UNIT_START = snapshot_systemd_user_unit(_USER_UNIT_PATH)
    except Exception as exc:
        _USER_UNIT_START_ERROR = f"起始快照讀取失敗：{type(exc).__name__}: {exc}"


def _stage3_side() -> tuple[str, str] | None:
    """本側的 (side role, daemon implementation)；不在 Stage 3 時為 None。身分不完整時整個 session 以用法錯誤結束。"""
    try:
        return stage3_side()
    except ValueError as exc:
        raise pytest.UsageError(str(exc)) from exc


@pytest.hookimpl(tryfirst=True)
def pytest_collection_modifyitems(
    config: pytest.Config, items: list[pytest.Item]
) -> None:
    """本側沒有 Rust daemon 時，保留凍結 argv，於 collection 階段排除需要它的節點。

    Stage 1B 以 label `rust-1b` 辨識；Stage 3 兩側 label 都是 `rust-*`，改依本側 daemon implementation（機制設計 r4 ID-7）。
    """
    side = _stage3_side()
    lacks_rust_daemon = ab_label() == "rust-1b" if side is None else side[1] == "python"
    if not lacks_rust_daemon:
        return
    deselected = [
        item for item in items if item.get_closest_marker("rust_daemon_only") is not None
    ]
    if not deselected:
        return
    deselected_ids = {id(item) for item in deselected}
    items[:] = [item for item in items if id(item) not in deselected_ids]
    config.hook.pytest_deselected(items=deselected)


@pytest.hookimpl(tryfirst=True)
def pytest_pyfunc_call(pyfuncitem: pytest.Function) -> bool | None:
    """`pidns_rig` 案例於獨立 user+pid+mount namespace 內重跑整個 nodeid（bridge、daemon、CLI 同一 namespace）。

    已位於隔離 namespace 時（ab_blackbox.sh 整段重入、或子行程）回 None 由原函式執行；
    無法以非特權 unshare 建立 namespace 時 skip 並註明能力原因，絕不 PASS、不退回 --force-spawn。
    """
    if pyfuncitem.get_closest_marker("pidns_rig") is None or os.name != "posix":
        return None
    from bb_l15 import in_isolated_pidns, run_nodeid_in_pidns

    if in_isolated_pidns():
        return None
    outcome, message = run_nodeid_in_pidns(pyfuncitem.nodeid, pyfuncitem.config.rootpath)
    if outcome in ("unavailable", "skipped"):
        pytest.skip(message)
    if outcome == "failed":
        pytest.fail(message, pytrace=False)
    return True


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_call(item: pytest.Item):
    """夾具（setup）與測試本體建立設定之後，逐案例記錄各隔離根的 config_digest（G4-ab1b-config-digest）。

    僅在 `SW_AB_CONFIGLOG` 有值（A／B 身分執行）時計算摘要；一般 pytest 執行只清空登記表。
    """
    yield
    log = os.environ.get(_config_digest.LOG_ENV)
    if log:
        _config_digest.record_items(Path(log), item.nodeid, list(ISOLATED_ROOTS))
    ISOLATED_ROOTS.clear()


def pytest_runtest_setup(item: pytest.Item) -> None:
    # 每個案例的隔離根由本案例的 setup 與 call 階段登記；開頭清空，避免承接前一案例（含 setup 失敗者）的殘留。
    ISOLATED_ROOTS.clear()
    # 獨立執行（--confcutdir）不載入 root conftest 的平台 skip；Windows 上 posix_only 案例以
    # applicability.json 的鍵 "posix_only" 為原因 SKIP，比較器才會判為合法的不適用。
    if item.get_closest_marker("posix_only") and os.name == "nt":
        pytest.skip("posix_only")
    if item.get_closest_marker("windows_native") and os.name != "nt":
        pytest.skip("windows_native：須於原生 Windows 執行（證據不足，非 PASS）")
    # Stage 3（機制設計 r4 ID-7）：rust_only 是「契約只在 Rust 側成立」，依 side role；needs_py_daemon 依 daemon 實作。
    side = _stage3_side()
    if item.get_closest_marker("rust_only"):
        from bb_harness import is_rust
        if not (is_rust() if side is None else side[0] == "candidate"):
            pytest.skip("rust-only contract")
    if item.get_closest_marker("needs_py_daemon") and side is not None and side[1] == "rust":
        pytest.skip("needs python daemon")


@pytest.fixture(scope="session")
def update_bundles() -> tuple[Path, Path]:
    from bb_l15 import update_bundles as prepare_update_bundles

    return prepare_update_bundles()


@pytest.fixture
def env(tmp_path: Path) -> dict[str, str]:
    from bb_harness import isolated_env
    return isolated_env(tmp_path)


@pytest.fixture
def stubd(tmp_path: Path):
    from bb_stubd import StubDaemon
    made: list[StubDaemon] = []

    def _make(script: dict, *, transport: str = "tcp" if os.name == "nt" else "unix") -> StubDaemon:
        wd = tmp_path / f"stub{len(made)}"
        wd.mkdir(parents=True, exist_ok=True)
        d = StubDaemon(wd, script, transport=transport)
        d.start()
        made.append(d)
        return d

    yield _make
    for d in made:
        d.stop()


@pytest.fixture
def py_daemon(tmp_path: Path, env: dict[str, str]):
    from bb_daemon import PyDaemon
    daemons: list[PyDaemon] = []

    def _make(
        *,
        profile_dir: Path | None = None,
        socket: str | None = None,
        lock: Path | None = None,
        custom_env: dict[str, str] | None = None,
    ) -> PyDaemon:
        pdir = profile_dir or (tmp_path / f"profiles{len(daemons)}")
        pdir.mkdir(parents=True, exist_ok=True)
        sock = socket or str(tmp_path / f"py_daemon{len(daemons)}.sock")
        lck = lock or (tmp_path / f"py_daemon{len(daemons)}.lock")
        d = PyDaemon(custom_env or env, profile_dir=pdir, socket=sock, lock=lck)
        daemons.append(d)
        return d

    yield _make
    for d in daemons:
        d.stop()


@pytest.fixture
def faketarget(tmp_path: Path):
    from bb_faketarget import FakeTarget
    ft = FakeTarget(tmp_path / "fake-workdir")
    yield ft
    ft.stop()


@pytest.fixture
def p7(tmp_path: Path):
    """P7（Slice 2.3）黑箱 rig（Task 18A）：``p7.start(profile, [FakeTarget(...)])`` 後以 ``p7.cli(...)`` 操作。"""
    from bb_p7 import P7Rig
    rig = P7Rig(tmp_path / "p7")
    yield rig
    rig.stop()


@pytest.fixture(scope="session", autouse=True)
def _no_system_config() -> None:
    if os.name == "nt":
        prog_data = os.environ.get("ProgramData", r"C:\ProgramData")
        cfg = Path(prog_data) / "serialwrap" / "config.yaml"
    else:
        cfg = Path("/etc/serialwrap/config.yaml")
    if cfg.exists():
        pytest.fail("基礎設施錯誤：系統 config 會穿透隔離（SC-09），證據不足")


@pytest.fixture(scope="session", autouse=True)
def _artifact_identity() -> None:
    from bb_harness import cli_prefix, is_rust
    cli_env = os.environ.get("SERIALWRAP_CLI_EXE")
    if cli_env == "/bin/serialwrap" and not Path("/bin/serialwrap").exists():
        sw_bundle = os.environ.get("SW_BUNDLE")
        if sw_bundle:
            os.environ["SERIALWRAP_CLI_EXE"] = str(Path(sw_bundle) / "bin" / "serialwrap")
    prefix = cli_prefix()
    target_path = Path(prefix[-1])
    if not target_path.exists():
        pytest.fail(f"受測 CLI 不存在（{target_path}），證據不足")
    try:
        with open(target_path, "rb") as f:
            magic = f.read(4)
    except OSError as e:
        pytest.fail(f"受測 CLI 不可讀（{target_path}）：{e}，證據不足")

    rust_mode = is_rust()
    if rust_mode:
        is_elf = magic.startswith(b"\x7fELF")
        is_pe = magic.startswith(b"MZ")
        if not (is_elf or is_pe):
            pytest.fail("A/B 標籤與受測 artifact 不符")
        manifest_path = Path(os.path.realpath(target_path)).parent.parent / "release-manifest.json"
        if manifest_path.exists():
            try:
                mdata = json.loads(manifest_path.read_text(encoding="utf-8"))
            except (json.JSONDecodeError, OSError) as e:
                pytest.fail(f"release-manifest.json 解析失敗（{manifest_path}）：{e}，證據不足")
            if mdata.get("components", {}).get("cli", {}).get("implementation") != "rust":
                pytest.fail("A/B 標籤與受測 artifact 不符")
    else:
        is_py = target_path.name.endswith(".py")
        is_shebang = magic.startswith(b"#!")
        if not (is_py or is_shebang):
            pytest.fail("A/B 標籤與受測 artifact 不符")


@pytest.hookimpl(tryfirst=True)
def pytest_sessionfinish(session: pytest.Session, exitstatus: int) -> None:
    if _RUST_SESSION:
        failure = _USER_UNIT_START_ERROR
        if failure is None and (_USER_UNIT_PATH is None or _USER_UNIT_START is None):
            failure = "起始快照未建立"
        if failure is None:
            try:
                current = snapshot_systemd_user_unit(_USER_UNIT_PATH)
            except Exception as exc:
                failure = f"結束快照讀取失敗：{type(exc).__name__}: {exc}"
            else:
                if current != _USER_UNIT_START:
                    failure = f"user unit 快照改變：{_USER_UNIT_PATH} 起始={_USER_UNIT_START!r} 結束={current!r}"
        if failure is not None:
            print(f"Rust 黑箱 user unit 防線失敗：{failure}", file=sys.stderr)
            if session.exitstatus in (None, pytest.ExitCode.OK):
                session.exitstatus = pytest.ExitCode.TESTS_FAILED

    confcutdir = session.config.getoption("confcutdir", None)
    if confcutdir:
        here = Path(__file__).resolve().parent
        if Path(str(confcutdir)).resolve() == here:
            assert "sw_core" not in sys.modules, (
                f"sw_core leaked into blackbox test process: {[m for m in sys.modules if m.startswith('sw_core')]}"
            )

