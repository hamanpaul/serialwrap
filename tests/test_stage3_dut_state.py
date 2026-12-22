# tests/test_stage3_dut_state.py
"""P9-T5：乾淨 DUT 狀態與實例隔離（tools/stage3/dut_state.py）的替身驅動紅燈測試。

依據 plans/10-stage3-canary.md Task 5，以及 2026-12-01 編排者裁決「T5（乾淨 DUT 狀態與實例隔離）設計對照」：
- l1.5 的 `verify_clean` 只是「實例新鮮度自檢」，不是 DUT 乾淨證據；
- l1.5 env 先刪除全部 `SERIALWRAP_*`，再放入 T5 管理的鍵；`DAEMON_ENV_FILE` 指向實例內的空檔；
- Windows l1.5 的 allowlist 只設 daemon 端，空項或重複一律 HARNESS_MANIFEST_INVALID；
- l2／l3 必須有 endpoint；reset／fingerprint 沒設即違規；reset 後有界輪詢等 READY；
- fingerprint 以 `proc.run_json` 解析，值須為字串，`re.fullmatch` 加 `re.ASCII`；
- state.json 讀不到或損壞即違規；AB_LABEL 格式與 CLI 種類一致。

本檔為 core_portable：Linux 與 Windows CI 都會執行。不得 import `sw_core`、不得使用 symlink 或平台條件 skip；
POSIX 專屬行為（/tmp 暫存 RUN_DIR、權限、symlink）在 `tests/test_stage3_dut_state_posix.py`。
`tools.stage3.dut_state` 一律在函式內延遲 import，使紅燈為每個測試各自的 ModuleNotFoundError。
"""
from __future__ import annotations

import ast
import dataclasses
import importlib
import json
import os
import re
import shutil
from pathlib import Path
from typing import Any

import pytest

import stage3_fakes as fakes
from tools.stage3 import ab_manifest, jsonio
from tools.stage3.reason_codes import HarnessError

# 本檔混合不同平台與資源的測試，依 tests/test_resource_markers.py 的規則，marker 一律放在函式層。

REPO_ROOT = Path(__file__).resolve().parents[1]
ENDPOINT = "tcp://127.0.0.1:48700"
HW: dict[str, Any] = {
    "dut.boards": ["COM0"],
    "dut.reset_argv": ["{cli_exe}", "rig", "reset"],
    "dut.fingerprint_argv": ["{cli_exe}", "rig", "fingerprint"],
    "dut.expected_fingerprint": {"uptime_s": "[0-9]{1,3}"},
    "endpoint": ENDPOINT,
}
FP_OK = {"rc": 0, "stdout": json.dumps({"uptime_s": "42"})}
RESET_OK = {"rc": 0, "stdout": ""}


# ---------------------------------------------------------------- 共用工具


def _dut() -> Any:
    return importlib.import_module("tools.stage3.dut_state")


def _install_schemas(root: Path) -> None:
    for name in ("ab_manifest.schema.json", "stage3_trusted_pair_map.schema.json"):
        target = root / "tests" / "acceptance" / name
        if not target.exists():
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes((REPO_ROOT / "tests" / "acceptance" / name).read_bytes())


def _load(tmp_path: Path, **overrides: Any) -> Any:
    """載入合成 manifest；載入本身不得包在 pytest.raises 裡（避免別的錯誤讓反例通過）。"""
    path = fakes.write_ab_manifest(tmp_path, **overrides)
    _install_schemas(tmp_path)
    return ab_manifest.load_manifest(path, repo_root=tmp_path)


def _hw(tmp_path: Path, *, layer: str = "l2", **overrides: Any) -> Any:
    values = dict(HW)
    values.update(overrides)
    return _load(tmp_path, layer=layer, **values)


def _win_l15(tmp_path: Path, allowlist: list[str], *, pair: dict[str, str] | None = None) -> Any:
    values: dict[str, Any] = {"test_device_allowlist": allowlist}
    if pair is not None:
        values.update({"dut.transport": "com0com-pair", "dut.com_pair": pair})
    return _load(tmp_path, platform="windows", stage="2.4", **values)


def _bench_env(tmp_path: Path) -> dict[str, str]:
    """l2／l3 不隔離目錄：以空的 bench state 目錄取代主機真實的 state.json。"""
    state_dir = tmp_path / "bench-state"
    state_dir.mkdir(exist_ok=True)
    return {"SERIALWRAP_STATE_DIR": str(state_dir)}


def _sessions(*rows: tuple[str, str], ok: bool = True) -> dict[str, Any]:
    return {"rc": 0, "stdout": json.dumps({"ok": ok, "sessions": [{"com": c, "state": s} for c, s in rows]})}


def _hw_runner(*, reset: list[dict] | None = None, fingerprint: list[dict] | None = None,
               sessions: list[dict] | None = None) -> Any:
    return fakes.RecordingRunner({
        "cli:rig reset": reset if reset is not None else [RESET_OK],
        "cli:rig fingerprint": fingerprint if fingerprint is not None else [FP_OK],
        "cli:session list": sessions if sessions is not None else [_sessions(("COM0", "READY"))],
    })


def _simulate_windows_host(monkeypatch: Any, dut: Any) -> None:
    """沿用主機判斷 seam，在任一 CI 主機模擬 Windows env 語意。"""
    monkeypatch.setattr(dut, "os", type("WindowsOs", (), {"name": "nt", "path": os.path, "lstat": os.lstat})())


def _fresh(m: Any, tmp_path: Path, *, side: int = 0, round: int = 1, base_env: dict[str, str] | None = None,
           base_dir: Path | None = None) -> Any:
    return _dut().fresh_instance(m, m.sides[side], round=round, base_dir=base_dir or tmp_path / "out",
                                 base_env={} if base_env is None else base_env)


def _verify(m: Any, inst: Any, runner: Any = None, *, side: int = 0, **kw: Any) -> list[str]:
    clock = fakes.FakeClock()
    extra = {} if runner is None else {"run": runner}
    return _dut().verify_clean(m, inst, m.sides[side], clock=clock.now, sleep=clock.sleep, **extra, **kw)


def _simulate_windows_os_module(monkeypatch: Any, dut: Any) -> Any:
    """以只覆寫 name 的代理模擬 Windows，其他 os 屬性都委派給主機 os。"""
    real_os = os

    class WindowsOs:
        name = "nt"

        def __getattr__(self, name: str) -> Any:
            return getattr(real_os, name)

    windows_os = WindowsOs()
    monkeypatch.setattr(dut, "os", windows_os)
    return windows_os


def _plain(value: Any) -> Any:
    """把唯讀 mapping（MappingProxyType 等）遞迴轉成可修改的 dict／list。"""
    if hasattr(value, "items"):
        return {key: _plain(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [_plain(item) for item in value]
    return value


def _raises(code: str, fn: Any, *, match: str | None = None) -> HarnessError:
    with pytest.raises(HarnessError) as caught:
        fn()
    assert caught.value.code == code
    if match is not None:
        assert match in str(caught.value)
    return caught.value


def _inject_os_error(monkeypatch: Any, dut: Any, name: str, target: Path, error_type: type[OSError]) -> None:
    """只讓指定路徑的系統呼叫失敗，其餘 pytest／tmp_path 路徑仍走原函式。"""
    original = getattr(dut.os, name)
    wanted = os.path.normcase(os.path.abspath(str(target)))

    def fail_target(path: Any, *args: Any, **kwargs: Any) -> Any:
        try:
            candidate = os.path.normcase(os.path.abspath(os.fspath(path)))
        except (TypeError, ValueError):
            candidate = None
        if candidate == wanted:
            raise error_type(f"injected {error_type.__name__}")
        return original(path, *args, **kwargs)

    monkeypatch.setattr(dut.os, name, fail_target)


@pytest.fixture
def instances():
    """收集建立的實例，結束時清理（cleanup 必須可重入）。"""
    items: list[Any] = []
    yield items
    for inst in items:
        _dut().cleanup_instance(inst)


# ---------------------------------------------------------------- 實例建立與隔離（plan 列出的測試）


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_b_instance_never_reuses_a_root(tmp_path, instances):
    m = _load(tmp_path)
    a = _fresh(m, tmp_path, side=0, base_env={"SERIALWRAP_ENDPOINT": "tcp://x"})
    instances.append(a)
    b = _fresh(m, tmp_path, side=1, base_env={"SERIALWRAP_ENDPOINT": "tcp://x"})
    instances.append(b)
    assert a.root != b.root
    for key in _dut().ISOLATED_DIR_KEYS:
        assert a.env[key] != b.env[key], key
    assert "SERIALWRAP_ENDPOINT" not in a.env   # base_env 帶入此值，必須被移除（非空洞斷言）
    assert a.env["SERIALWRAP_DAEMON_EXE"] == str(m.sides[0].daemon_exe)
    assert b.env["SERIALWRAP_DAEMON_EXE"] == str(m.sides[1].daemon_exe)
    assert a.env["SERIALWRAP_CLI_EXE"] == str(m.sides[0].cli_exe)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_reused_root_rejected(tmp_path, instances):
    m = _load(tmp_path)
    instances.append(_fresh(m, tmp_path))
    _raises("HARNESS_DUT_NOT_CLEAN", lambda: _fresh(m, tmp_path), match="instance root reused")


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_side_env_marks_side():
    assert _dut().side_env({}, side="B", round=2) == {"SW_STAGE3_SIDE": "B", "SW_STAGE3_ROUND": "2"}


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("bad_round", [0, -1, True, "1", 1.0], ids=["zero", "negative", "bool", "str", "float"])
def test_round_must_be_positive_int(tmp_path, bad_round):
    m = _load(tmp_path)
    _raises("HARNESS_MANIFEST_INVALID", lambda: _dut().fresh_instance(
        m, m.sides[0], round=bad_round, base_dir=tmp_path / "out", base_env={}))
    assert not (tmp_path / "out").exists() or not any((tmp_path / "out").iterdir())


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_relative_base_dir_yields_absolute_paths(tmp_path, instances, monkeypatch):
    m = _load(tmp_path)
    monkeypatch.chdir(tmp_path)
    inst = _dut().fresh_instance(m, m.sides[0], round=1, base_dir=Path("out"), base_env={})
    instances.append(inst)
    assert inst.root.is_absolute()
    assert inst.root == (tmp_path / "out" / "r1-A").resolve()
    for key in _dut().ISOLATED_DIR_KEYS + _dut().EXPLICIT_KEYS:
        assert Path(inst.env[key]).is_absolute(), key


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_instance_env_is_read_only_and_hidden_from_repr(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path, base_env={"SW_T5_SECRET_PROBE": "hunter2"})
    instances.append(inst)
    assert inst.env["SW_T5_SECRET_PROBE"] == "hunter2"
    assert "hunter2" not in repr(inst)
    with pytest.raises(TypeError):
        inst.env["SERIALWRAP_STATE_DIR"] = "elsewhere"  # type: ignore[index]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_fresh_instance_rejects_side_not_in_manifest(tmp_path):
    m = _load(tmp_path)
    foreign = dataclasses.replace(m.sides[0], label="C")
    _raises("HARNESS_MANIFEST_INVALID", lambda: _dut().fresh_instance(
        m, foreign, round=1, base_dir=tmp_path / "out", base_env={}))


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_report_dir_created_under_root(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    assert inst.report_dir == inst.root / "report"
    assert inst.report_dir.is_dir()


# ---------------------------------------------------------------- l1.5 env 的穿透（裁決 3）


def _conftest_keys() -> tuple[set[str], set[str]]:
    """以 AST 讀 tests/conftest.py：被覆寫成隔離路徑的鍵，以及被 pop 的鍵（不 import 產品）。"""
    tree = ast.parse((REPO_ROOT / "tests" / "conftest.py").read_text(encoding="utf-8"))
    assigned: set[str] = set()
    popped: set[str] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if (isinstance(target, ast.Subscript) and isinstance(target.slice, ast.Constant)
                        and isinstance(target.slice.value, str) and target.slice.value.startswith("SERIALWRAP_")):
                    assigned.add(target.slice.value)
        if isinstance(node, (ast.Tuple, ast.List, ast.Set)):
            values = [e.value for e in node.elts if isinstance(e, ast.Constant) and isinstance(e.value, str)]
            if values and all(v.startswith("SERIALWRAP_") for v in values) and len(values) >= 3:
                popped.update(values)
    return assigned, popped


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_isolated_dir_keys_match_conftest_overrides():
    assigned, _ = _conftest_keys()
    managed_extra = {"SERIALWRAP_INSTALL_ROOT", "SERIALWRAP_TEST_SYSTEM_CONFIG_PATH"}
    assert assigned - managed_extra == set(_dut().ISOLATED_DIR_KEYS)
    assert len(_dut().ISOLATED_DIR_KEYS) == len(set(_dut().ISOLATED_DIR_KEYS)) == 9


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_drops_every_inherited_serialwrap_key(tmp_path, instances):
    """先刪除全部 SERIALWRAP_*：conftest 會 pop 的鍵與產品另外讀的鍵，外層值都不得留在實例 env。"""
    _, popped = _conftest_keys()
    extra = {
        "SERIALWRAP_TCP_PORT", "SERIALWRAP_BENCHES_FILE", "SERIALWRAP_DAEMON_ENV_FILE", "SERIALWRAP_INSTALL_ROOT",
        "SERIALWRAP_RPC_BACKEND", "SERIALWRAP_LOCK_BACKEND", "SERIALWRAP_DEVICE_BACKEND", "SERIALWRAP_SERIAL_BACKEND",
        "SERIALWRAP_SOCKET_GROUP", "SERIALWRAP_TEST_UPDATE_SOCKET", "SERIALWRAP_SOME_FUTURE_KEY",
    }
    leak = {key: f"LEAK-{key}" for key in popped | extra}
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path, base_env={**leak, "SW_T5_PROBE": "kept"})
    instances.append(inst)
    leaked = sorted(key for key, value in inst.env.items() if value.startswith("LEAK-"))
    assert leaked == []
    assert inst.env["SW_T5_PROBE"] == "kept"
    assert not any(key.startswith("SERIALWRAP_") and key not in _managed_keys() for key in inst.env)


def _managed_keys() -> set[str]:
    dut = _dut()
    return (set(dut.ISOLATED_DIR_KEYS) | set(dut.EXPLICIT_KEYS) | set(dut.ARTIFACT_KEYS)
            | {"SERIALWRAP_INSTALL_ROOT", "SERIALWRAP_TEST_SYSTEM_CONFIG_PATH", "SERIALWRAP_DAEMON_ENV_FILE",
               "SERIALWRAP_TEST_DEVICE_ALLOWLIST"})


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_isolated_env_points_under_root(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path, base_env={"SERIALWRAP_ENDPOINT": "tcp://x", "SERIALWRAP_TEST_DEVICE_ALLOWLIST": "COM9"})
    instances.append(inst)
    root = inst.root
    for key in _dut().ISOLATED_DIR_KEYS:
        if key == "SERIALWRAP_RUN_DIR" and os.name != "nt":
            continue  # POSIX 的 RUN_DIR 在 /tmp（AF_UNIX 路徑上限），見 posix 檔
        assert Path(inst.env[key]).parent == root, key
        assert Path(inst.env[key]).is_dir(), key
    assert inst.env["SERIALWRAP_PROFILE_DIR"] == str(root / "profiles")
    assert inst.env["SERIALWRAP_DATA_DIR"] == str(root / "data")
    assert inst.env["SERIALWRAP_TTYMCU_PATH"] == str(root / "run" / "dev" / "ttyMCU")
    assert inst.env["SERIALWRAP_EVENTS_LOG_PATH"] == str(root / "events" / "events.ndjson")
    assert "SERIALWRAP_ENDPOINT" not in inst.env
    assert "SERIALWRAP_TEST_DEVICE_ALLOWLIST" not in inst.env   # linux：不重設，外層值已移除
    assert Path(inst.env["SERIALWRAP_RUN_DIR"]).is_dir()


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_system_config_and_install_root_inside_instance(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path, base_env={"SERIALWRAP_TEST_SYSTEM_CONFIG_PATH": "/etc/serialwrap/config.yaml",
                                         "SERIALWRAP_INSTALL_ROOT": "/opt/host-install"})
    instances.append(inst)
    system_config = Path(inst.env["SERIALWRAP_TEST_SYSTEM_CONFIG_PATH"])
    assert inst.root in system_config.parents
    assert not system_config.exists()   # 產品不得退回讀 /etc；實例內此路徑不存在即「沒有 system config」
    assert inst.root in Path(inst.env["SERIALWRAP_INSTALL_ROOT"]).parents


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_daemon_env_file_is_empty_file_inside_instance(tmp_path, instances, monkeypatch):
    """裁決 3 修改點：DAEMON_ENV_FILE 指向實例內內容為空的檔案，不是空字串。

    反例：外層 env 指向帶帳密的檔案、預設路徑（家目錄下）也有帳密檔時，實例 env 不得指向它們，
    帳密內容也不得出現在實例 env 的任何值中。實際 daemon 是否讀取由 T5B／func-test 驗證。
    """
    home = tmp_path / "home"
    home.mkdir()
    secret = "SW_T5_PASSWORD=hunter2\n"
    (home / "OPI.env").write_text(secret, encoding="utf-8")
    host_creds = tmp_path / "host-creds.env"
    host_creds.write_text(secret, encoding="utf-8")
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("USERPROFILE", str(home))
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path, base_env={"SERIALWRAP_DAEMON_ENV_FILE": str(host_creds), "HOME": str(home)})
    instances.append(inst)
    env_file = Path(inst.env["SERIALWRAP_DAEMON_ENV_FILE"])
    assert env_file != host_creds and env_file != home / "OPI.env"
    assert inst.root in env_file.parents
    assert env_file.is_file() and env_file.read_bytes() == b""
    assert not any("hunter2" in value for value in inst.env.values())


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_default_base_env_comes_from_process_env(tmp_path, instances, monkeypatch):
    monkeypatch.setenv("SERIALWRAP_ENDPOINT", "tcp://host")
    monkeypatch.setenv("SERIALWRAP_TEST_DEVICE_ALLOWLIST", "COM9")
    monkeypatch.setenv("SW_T5_PROBE", "kept")
    m = _load(tmp_path)
    inst = _dut().fresh_instance(m, m.sides[0], round=1, base_dir=tmp_path / "out")
    instances.append(inst)
    assert "SERIALWRAP_ENDPOINT" not in inst.env
    assert "SERIALWRAP_TEST_DEVICE_ALLOWLIST" not in inst.env
    assert inst.env["SW_T5_PROBE"] == "kept"
    assert inst.env["SW_STAGE3_SIDE"] == "A"


# ---------------------------------------------------------------- artifact env 與 AB_LABEL（裁決 10）


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_artifact_env_selects_side_artifacts(tmp_path):
    m = _load(tmp_path)
    env = _dut().artifact_env(m, m.sides[1])
    assert set(env) == set(_dut().ARTIFACT_KEYS)
    assert env["SERIALWRAP_CLI_EXE"] == str(m.sides[1].cli_exe)
    assert env["SERIALWRAP_DAEMON_EXE"] == str(m.sides[1].daemon_exe)


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(("stage", "expected_prefix"), [("3", ("rust", "rust")), ("1B", ("python", "rust"))])
def test_ab_label_prefix_follows_cli_implementation(tmp_path, stage, expected_prefix):
    """label 以 rust 開頭與否，必須與該側 release manifest 的 components.cli.implementation 一致。"""
    m = _load(tmp_path, stage=stage)
    labels = [_dut().artifact_env(m, side)["SERIALWRAP_AB_LABEL"] for side in m.sides]
    for label, prefix, side in zip(labels, expected_prefix, m.sides):
        assert re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", label), label
        assert label.startswith("rust") is (prefix == "rust"), label
        assert ab_manifest._impl(side.manifest_doc, "cli") == prefix
    assert labels[0] != labels[1]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("implementation", ["", "go", None, 1], ids=["empty", "unknown", "missing", "non-string"])
def test_ab_label_unknown_cli_kind_is_invalid(tmp_path, implementation):
    m = _load(tmp_path)
    doc = _plain(m.sides[1].manifest_doc)
    if implementation is None:
        doc["components"]["cli"].pop("implementation")
    else:
        doc["components"]["cli"]["implementation"] = implementation
    side = dataclasses.replace(m.sides[1], manifest_doc=doc)
    _raises("HARNESS_MANIFEST_INVALID", lambda: _dut().artifact_env(m, side))


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("run_id", ["abc.def", "abc_def", "abc-def"])
def test_ab_label_normalizes_run_id_to_label_format(tmp_path, run_id):
    m = _load(tmp_path)
    m = dataclasses.replace(m, run_id=run_id)
    label = _dut().artifact_env(m, m.sides[1])["SERIALWRAP_AB_LABEL"]
    assert re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", label), label
    assert "abc-def" in label


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("run_id", ["a..b", "a._b", "-abc"])
def test_ab_label_rejects_run_id_that_cannot_form_valid_label(tmp_path, run_id):
    m = dataclasses.replace(_load(tmp_path), run_id=run_id)
    _raises("HARNESS_MANIFEST_INVALID", lambda: _dut().artifact_env(m, m.sides[1]))


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    "run_id",
    ["s21-x", "1b", "1a", "1a-win", "s22", "s29-y", "p7", "p7-ab", "linux", "s21_x", "1b.dev",
     "s210", "s21extra", "s29x"],
)
def test_ab_label_rejects_reserved_gate_run_slug(tmp_path, run_id):
    """run_slug 落在既有 gate 專用 label 的保留前綴時拒收，避免誤觸 contract_blackbox 依 label 選擇或延後節點。

    保留清單與來源行號見 plan 10 Task 5 的 `artifact_env`；正規化（`.`、`_` 換成 `-`）之後才比對。
    兩側都要拒收，與 CLI 種類無關。`s2[0-9]` 後面不要求分界：slice21 以 `startswith("rust-s21")`
    判斷，`s210`、`s21extra` 也會被誤認。
    """
    m = dataclasses.replace(_load(tmp_path, stage="1B"), run_id=run_id)
    for side in m.sides:
        _raises("HARNESS_MANIFEST_INVALID", lambda side=side: _dut().artifact_env(m, side))


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("run_id", ["s2x", "s2", "linuxish", "test-1b", "p70", "1c", "x-s21"])
def test_ab_label_accepts_run_slug_outside_reserved_prefixes(tmp_path, run_id):
    """正向對照：`1a`、`1b`、`p7`、`linux` 須以 `-` 或結尾分界才算保留字；`s2` 後面不是數字也不算。"""
    m = dataclasses.replace(_load(tmp_path), run_id=run_id)
    label = _dut().artifact_env(m, m.sides[1])["SERIALWRAP_AB_LABEL"]
    assert label == f"rust-{run_id}-b"


# ---------------------------------------------------------------- Windows l1.5 allowlist（裁決 2）


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_windows_allowlist_env(tmp_path, instances):
    m = _win_l15(tmp_path, ["COM20", "COM21"], pair={"daemon_side": "COM20", "bridge_side": "COM21"})
    inst = _fresh(m, tmp_path, base_env={"SERIALWRAP_TEST_DEVICE_ALLOWLIST": "COM99"})
    instances.append(inst)
    assert inst.env["SERIALWRAP_TEST_DEVICE_ALLOWLIST"] == "COM20"   # 只放 daemon 端；外層舊值被移除後重設


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("allowlist", [["COM20", ""], [" "], ["COM20", "com20"], ["COM20", "COM20"]],
                         ids=["empty-entry", "blank-entry", "casefold-duplicate", "duplicate"])
def test_allowlist_empty_or_duplicate_entry_fails_closed(tmp_path, allowlist):
    m = _win_l15(tmp_path, allowlist, pair={"daemon_side": "COM20", "bridge_side": "COM21"})
    _raises("HARNESS_MANIFEST_INVALID", lambda: _fresh(m, tmp_path))


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_allowlist_daemon_side_must_be_declared(tmp_path):
    m = _win_l15(tmp_path, ["COM21"], pair={"daemon_side": "COM20", "bridge_side": "COM21"})
    _raises("HARNESS_MANIFEST_INVALID", lambda: _fresh(m, tmp_path))


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_allowlist_not_set_without_com_pair(tmp_path, instances):
    m = _win_l15(tmp_path, ["COM20"])
    inst = _fresh(m, tmp_path, base_env={"SERIALWRAP_TEST_DEVICE_ALLOWLIST": "COM99"})
    instances.append(inst)
    assert "SERIALWRAP_TEST_DEVICE_ALLOWLIST" not in inst.env


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_allowlist_not_set_off_windows(tmp_path, instances):
    m = _load(tmp_path, test_device_allowlist=["COM9"])
    inst = _fresh(m, tmp_path, base_env={"SERIALWRAP_TEST_DEVICE_ALLOWLIST": "COM8"})
    instances.append(inst)
    assert "SERIALWRAP_TEST_DEVICE_ALLOWLIST" not in inst.env


# ---------------------------------------------------------------- l1.5 實例新鮮度自檢（裁決 1）


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_clean_passes(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    assert _verify(m, inst) == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_leftover_state_json_detected(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    (inst.root / "state" / "state.json").write_text("{}", encoding="utf-8")
    assert _verify(m, inst) == ["state.json present"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_leftover_wal_and_run_detected(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    (inst.root / "wal" / "raw.wal.ndjson").write_text("{}\n", encoding="utf-8")
    (Path(inst.env["SERIALWRAP_RUN_DIR"]) / "leftover.sock").write_text("", encoding="utf-8")
    assert _verify(m, inst) == ["wal not empty", "run dir not empty"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_windows_host_l15_wal_walk_and_iterative_delete_use_paths(tmp_path, instances, monkeypatch):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    dut = _dut()
    run_dir = inst.env["SERIALWRAP_RUN_DIR"]
    # R9-02：代理只在 context 內生效；離開後才以主機分支清理本測試的 RUN_DIR。
    with monkeypatch.context() as windows_patch:
        _simulate_windows_os_module(windows_patch, dut)

        wal = inst.root / "wal"
        assert _verify(m, inst) == []

        nested = wal / "one" / "two" / "three"
        nested.mkdir(parents=True)
        assert _verify(m, inst) == []

        (nested / "raw.wal.ndjson").write_text("{}\n", encoding="utf-8")
        assert _verify(m, inst) == ["wal not empty"]

        delete_tree = tmp_path / "windows-path-delete"
        (delete_tree / "one" / "two" / "three").mkdir(parents=True)
        (delete_tree / "one" / "two" / "three" / "leaf").write_text("x", encoding="utf-8")
        dut._iterative_rmtree(delete_tree)
        assert not os.path.lexists(str(delete_tree))

    assert dut.os is os
    assert dut.cleanup_instance(inst) == []
    if os.name != "nt":
        assert not os.path.lexists(run_dir)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_run_dir_dev_subdir_is_allowed(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    (Path(inst.env["SERIALWRAP_RUN_DIR"]) / "dev").mkdir(exist_ok=True)
    assert _verify(m, inst) == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_verify_clean_runs_no_commands(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    runner = fakes.RecordingRunner()
    assert _verify(m, inst, runner) == []
    assert runner.calls == []


# ---------------------------------------------------------------- profile 凍結


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_missing_profile_file_is_drift(tmp_path):
    m = _load(tmp_path)
    (tmp_path / "profiles" / "default.yaml").unlink()
    _raises("HARNESS_MANIFEST_DRIFT", lambda: _fresh(m, tmp_path))


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_profile_sha_mismatch_is_drift(tmp_path):
    m = _load(tmp_path)
    (tmp_path / "profiles" / "default.yaml").write_text("changed: true\n", encoding="utf-8")
    _raises("HARNESS_MANIFEST_DRIFT", lambda: _fresh(m, tmp_path))


def _with_profiles(tmp_path: Path, rows: list[tuple[str, Path]]) -> Any:
    manifest = fakes.write_ab_manifest(tmp_path)
    doc = json.loads(manifest.read_text(encoding="utf-8"))
    doc["profile_files"] = [{"path": rel, "sha256": jsonio.sha256_file(src)} for rel, src in rows]
    manifest.write_text(json.dumps(doc, ensure_ascii=False), encoding="utf-8")
    _install_schemas(tmp_path)
    return ab_manifest.load_manifest(manifest, repo_root=tmp_path)


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("other_name", ["default.yaml", "DEFAULT.yaml"], ids=["same", "casefold"])
def test_duplicate_profile_name_is_rejected(tmp_path, other_name):
    """不同目錄下同名（不分大小寫）的 profile 攤平到 root/profiles 會互相覆寫 → HARNESS_MANIFEST_INVALID。"""
    fakes.write_ab_manifest(tmp_path)
    src = tmp_path / "profiles" / "default.yaml"
    other = tmp_path / "other" / other_name
    other.parent.mkdir()
    shutil.copyfile(src, other)
    m = _with_profiles(tmp_path, [("profiles/default.yaml", src), (f"other/{other_name}", other)])
    _raises("HARNESS_MANIFEST_INVALID", lambda: _fresh(m, tmp_path))


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_profiles_copied_into_instance(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    copied = inst.root / "profiles" / "default.yaml"
    assert copied.read_bytes() == (tmp_path / "profiles" / "default.yaml").read_bytes()


# ---------------------------------------------------------------- l2／l3：設定與模板（裁決 4、5、11）


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_requires_endpoint(tmp_path):
    # L23-3（5B-3、D9 第 1 項）起，T3 載入即拒收沒有 endpoint 的 L2 manifest；這裡改以載入後
    # 清空 endpoint 的方式，繼續核對 dut_state 建實例時的第二道防線。
    m = dataclasses.replace(_hw(tmp_path), endpoint=None)
    assert m.endpoint is None
    _raises("HARNESS_MANIFEST_INVALID", lambda: _fresh(m, tmp_path, base_env=_bench_env(tmp_path)), match="endpoint")


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_verify_requires_endpoint_before_any_command(tmp_path):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner()
    _raises("HARNESS_MANIFEST_INVALID", lambda: _verify(dataclasses.replace(m, endpoint=""), inst, runner))
    assert runner.calls == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_clean_passes(tmp_path):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner()
    assert _verify(m, inst, runner) == []
    assert [c["sub"] for c in runner.calls] == ["rig reset", "session list", "rig fingerprint"]
    assert all(c["side"] == "A" and c["round"] == "1" for c in runner.calls)
    assert all(c["env"] == dict(inst.env) for c in runner.calls)
    assert all(isinstance(c["timeout"], (int, float)) and 0 < c["timeout"] < float("inf") for c in runner.calls)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l2_inherits_bench_env_but_pops_endpoint(tmp_path):
    m = _hw(tmp_path)
    bench = _bench_env(tmp_path)
    inst = _fresh(m, tmp_path, base_env={**bench, "SERIALWRAP_ENDPOINT": "tcp://elsewhere"})
    assert inst.env["SERIALWRAP_STATE_DIR"] == bench["SERIALWRAP_STATE_DIR"]
    assert "SERIALWRAP_ENDPOINT" not in inst.env
    assert inst.report_dir.is_dir()
    assert not (inst.root / "state").exists() and not (inst.root / "run").exists()
    assert not (inst.root / "run-dir.txt").exists()


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_unconfigured_reset_fails_closed(tmp_path):
    m = _hw(tmp_path, **{"dut.reset_argv": []})
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner()
    assert _verify(m, inst, runner) == ["dut reset not configured"]
    assert "rig reset" not in [c["sub"] for c in runner.calls]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("overrides", [{"dut.fingerprint_argv": []}, {"dut.expected_fingerprint": {}}],
                         ids=["no-command", "no-expected"])
def test_hardware_unconfigured_fingerprint_fails_closed(tmp_path, overrides):
    m = _hw(tmp_path, **overrides)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    assert _verify(m, inst, _hw_runner()) == ["dut fingerprint not configured"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_all_argv_rendered_before_reset(tmp_path):
    m = _hw(tmp_path, **{"dut.fingerprint_argv": ["{cli_exe}", "rig", "fingerprint", "{seed:04d}"]})
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner()
    _raises("HARNESS_MANIFEST_INVALID", lambda: _verify(m, inst, runner))
    assert runner.calls == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_invalid_fingerprint_pattern_rejected_before_reset(tmp_path):
    m = _hw(tmp_path, **{"dut.expected_fingerprint": {"uptime_s": "[0-9"}})
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner()
    _raises("HARNESS_MANIFEST_INVALID", lambda: _verify(m, inst, runner))
    assert runner.calls == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_empty_board_name_is_invalid(tmp_path):
    m = _hw(tmp_path, **{"dut.boards": ["COM0", ""]})
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner()
    _raises("HARNESS_MANIFEST_INVALID", lambda: _verify(m, inst, runner))
    assert runner.calls == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_templates_render_repo_root_and_out_dir(tmp_path):
    m = _hw(tmp_path, **{"dut.reset_argv": ["{repo_root}/r.sh", "{out_dir}"]})
    base_dir = tmp_path / "out"
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path), base_dir=base_dir)
    runner = _hw_runner()
    assert _verify(m, inst, runner) == []
    assert runner.calls[0]["argv"] == [f"{m.repo_root}/r.sh", str(base_dir.resolve())]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_verify_clean_rejects_side_mismatch(tmp_path):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner()
    _raises("HARNESS_MANIFEST_INVALID", lambda: _verify(m, inst, runner, side=1))
    assert runner.calls == []


# ---------------------------------------------------------------- l2／l3：reset（裁決 6）


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_reset_failure(tmp_path):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner(reset=[{"rc": 3}])
    assert _verify(m, inst, runner) == ["dut reset failed rc=3"]
    assert [c["sub"] for c in runner.calls] == ["rig reset"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_reset_timeout_reported(tmp_path):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner(reset=[{"rc": -1, "timed_out": True}])
    assert _verify(m, inst, runner) == ["dut reset timed out"]
    assert [c["sub"] for c in runner.calls] == ["rig reset"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_reset_oserror_is_reported_not_raised(tmp_path):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner()
    runner.raise_on("cli:rig reset", FileNotFoundError("no such reset tool"))
    assert _verify(m, inst, runner) == ["dut reset failed: FileNotFoundError"]


# ---------------------------------------------------------------- l2／l3：READY 等待與 session list（裁決 6）


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_board_not_ready(tmp_path):
    m = _hw(tmp_path, **{"dut.boards": ["COM0", "COM1"]})
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner(sessions=[_sessions(("COM0", "READY"), ("COM1", "ATTACHED"))])
    assert _verify(m, inst, runner) == ["board not READY: COM1", "dut not ready after reset"]
    assert "rig fingerprint" not in [c["sub"] for c in runner.calls]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_waits_until_boards_ready(tmp_path):
    m = _hw(tmp_path, **{"dut.boards": ["COM0", "COM1"]})
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner(sessions=[
        _sessions(("COM0", "RECOVERING"), ("COM1", "ATTACHED")),
        _sessions(("COM0", "READY"), ("COM1", "ATTACHED")),
        _sessions(("COM0", "READY"), ("COM1", "READY")),
    ])
    assert _verify(m, inst, runner) == []
    assert [c["sub"] for c in runner.calls].count("session list") == 3


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_ready_wait_is_bounded_by_timeout(tmp_path):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner(sessions=[_sessions(("COM0", "ATTACHED"))])
    clock = fakes.FakeClock()
    start = clock.now()
    result = _dut().verify_clean(m, inst, m.sides[0], run=runner, clock=clock.now, sleep=clock.sleep)
    assert result == ["board not READY: COM0", "dut not ready after reset"]
    assert _dut().READY_TIMEOUT_S == 120
    assert clock.now() - start == pytest.approx(_dut().READY_TIMEOUT_S, abs=1.0)
    polls = [c["sub"] for c in runner.calls].count("session list")
    assert 100 <= polls <= 122


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    ("elapsed", "expected"),
    [
        (120.001, ["board not READY: COM0", "dut not ready after reset"]),
        (120.0, []),
        (119.999, []),
    ],
    ids=["reply-after-deadline", "reply-at-deadline", "reply-before-deadline"],
)
def test_ready_reply_is_accepted_only_on_or_before_deadline(tmp_path, elapsed, expected):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    clock = fakes.FakeClock()
    runner = _hw_runner()
    runner.on("cli:session list", lambda _argv, _env: clock.sleep(elapsed))

    assert _dut().verify_clean(m, inst, m.sides[0], run=runner, clock=clock.now,
                               sleep=clock.sleep) == expected
    fingerprint_calls = [call for call in runner.calls if call["sub"] == "rig fingerprint"]
    assert bool(fingerprint_calls) is (elapsed <= _dut().READY_TIMEOUT_S)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_first_ready_poll_after_deadline_marks_every_board_not_ready(tmp_path):
    boards = ["COM0", "COM1"]
    m = _hw(tmp_path, **{"dut.boards": boards})
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    clock = fakes.FakeClock()
    runner = _hw_runner(sessions=[_sessions(("COM0", "READY"), ("COM1", "ATTACHED"))])
    runner.on("cli:session list", lambda _argv, _env: clock.sleep(_dut().READY_TIMEOUT_S + 1))

    assert _dut().verify_clean(m, inst, m.sides[0], run=runner, clock=clock.now,
                               sleep=clock.sleep) == [
        "board not READY: COM0", "board not READY: COM1", "dut not ready after reset",
    ]
    assert "rig fingerprint" not in [call["sub"] for call in runner.calls]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_late_ready_reply_keeps_last_pre_deadline_not_ready_boards(tmp_path):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    clock = fakes.FakeClock()
    runner = _hw_runner(sessions=[
        _sessions(("COM0", "ATTACHED")),
        _sessions(("COM0", "READY")),
    ])
    session_polls = 0

    def advance_on_late_poll(_argv, _env):
        nonlocal session_polls
        session_polls += 1
        if session_polls == 2:
            clock.sleep(_dut().READY_TIMEOUT_S)

    runner.on("cli:session list", advance_on_late_poll)

    assert _dut().verify_clean(m, inst, m.sides[0], run=runner, clock=clock.now,
                               sleep=clock.sleep) == ["board not READY: COM0", "dut not ready after reset"]
    assert "rig fingerprint" not in [call["sub"] for call in runner.calls]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_ready_poll_subprocess_timeout_is_bounded_by_remaining_time(tmp_path):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    clock = fakes.FakeClock()
    start = clock.now()
    base = _hw_runner(sessions=[_sessions(("COM0", "ATTACHED"))])
    calls: list[dict[str, Any]] = []
    advanced = False

    def run(argv, *, env=None, timeout=None, cwd=None, bytes_output=False):
        nonlocal advanced
        before = clock.now()
        result = base(argv, env=env, timeout=timeout, cwd=cwd, bytes_output=bytes_output)
        call = base.calls[-1]
        calls.append({"sub": call["sub"], "timeout": timeout, "before": before})
        if call["sub"] == "session list" and not advanced:
            advanced = True
            clock.sleep(75.0)
        return result

    assert _dut().verify_clean(m, inst, m.sides[0], run=run, clock=clock.now,
                               sleep=clock.sleep) == ["board not READY: COM0", "dut not ready after reset"]
    session_calls = [call for call in calls if call["sub"] == "session list"]
    assert len(session_calls) >= 2
    for call in session_calls:
        remaining = start + _dut().READY_TIMEOUT_S - call["before"]
        assert isinstance(call["timeout"], (int, float)) and 0 < call["timeout"] < float("inf")
        assert call["timeout"] <= remaining


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    ("sessions", "expected_boards"),
    [
        ([("COM0", "READY")], ["COM1"]),                                   # 回應中缺少的板子
        ([("COM0", "READY"), ("COM1", "READY"), ("COM1", "ATTACHED")], ["COM1"]),   # 重複列，任一非 READY
    ],
    ids=["missing-row", "duplicate-row"],
)
def test_session_list_missing_or_duplicate_rows_not_ready(tmp_path, sessions, expected_boards):
    m = _hw(tmp_path, **{"dut.boards": ["COM0", "COM1"]})
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner(sessions=[_sessions(*sessions)])
    assert _verify(m, inst, runner) == [f"board not READY: {b}" for b in expected_boards] + ["dut not ready after reset"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("session_result", [
    {"rc": 2, "stdout": ""},
    {"rc": -1, "stdout": "", "timed_out": True},
    {"rc": 0, "stdout": "not json"},
    _sessions(("COM0", "READY"), ok=False),
], ids=["rc-nonzero", "timeout", "non-json", "ok-false"])
def test_session_list_failure_is_not_ready(tmp_path, session_result):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner(sessions=[session_result])
    assert _verify(m, inst, runner) == ["board not READY: COM0", "dut not ready after reset"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("layer", ["l2", "l3"])
def test_session_list_passes_endpoint(tmp_path, layer):
    m = _hw(tmp_path, layer=layer)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner(sessions=[_sessions(*[(b, "READY") for b in m.dut.boards])])
    assert _verify(m, inst, runner) == []
    session_calls = [c for c in runner.calls if c["sub"] == "session list"]
    assert session_calls and all(c["argv"][1:] == ["--endpoint", m.endpoint, "session", "list"] for c in session_calls)


# ---------------------------------------------------------------- l2／l3：fingerprint（裁決 7）


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_fingerprint_mismatch(tmp_path):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner(fingerprint=[{"rc": 0, "stdout": json.dumps({"uptime_s": "9999"})}])
    assert _verify(m, inst, runner) == ["fingerprint mismatch: uptime_s"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    ("value", "pattern", "expected"),
    [
        ("12a", "[0-9]{1,3}", ["fingerprint mismatch: k"]),   # fullmatch，不得用 match／search
        ("123", "[0-9]{1,3}", []),
        (" 123", "[0-9]{1,3}", ["fingerprint mismatch: k"]),   # 不 strip
        ("１２３", "[0-9]{1,3}", ["fingerprint mismatch: k"]),  # 全形數字不是 ASCII
        ("٣", "\\d", ["fingerprint mismatch: k"]),             # re.ASCII：\d 不比對其他文字的數字
        (True, "true", ["fingerprint mismatch: k"]),           # 非字串值一律 mismatch
        (42, "[0-9]{1,3}", ["fingerprint mismatch: k"]),
        (None, ".*", ["fingerprint mismatch: k"]),
        ({"a": 1}, ".*", ["fingerprint mismatch: k"]),
    ],
    ids=["suffix", "exact", "leading-space", "fullwidth", "arabic-indic", "bool", "int", "null", "object"],
)
def test_fingerprint_value_rules(tmp_path, value, pattern, expected):
    m = _hw(tmp_path, **{"dut.expected_fingerprint": {"k": pattern}})
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner(fingerprint=[{"rc": 0, "stdout": json.dumps({"k": value})}])
    assert _verify(m, inst, runner) == expected


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_fingerprint_missing_key_is_mismatch(tmp_path):
    m = _hw(tmp_path, **{"dut.expected_fingerprint": {"a": ".*", "b": ".*"}})
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner(fingerprint=[{"rc": 0, "stdout": json.dumps({"a": "x"})}])
    assert _verify(m, inst, runner) == ["fingerprint mismatch: b"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("fingerprint_result", [
    {"rc": 3, "stdout": json.dumps({"uptime_s": "42"})},
    {"rc": 0, "stdout": "not json"},
    {"rc": 0, "stdout": "[1, 2]"},
    {"rc": -1, "stdout": "", "timed_out": True},
    {"rc": 0, "stdout": '{"uptime_s": ' + "9" * 5000 + "}"},
    {"rc": 0, "stdout": "[" * 100000},
], ids=["rc-nonzero", "non-json", "json-not-object", "timeout", "huge-int", "deep-nesting"])
def test_fingerprint_command_failure_is_unavailable(tmp_path, fingerprint_result):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner(fingerprint=[fingerprint_result])
    assert _verify(m, inst, runner) == ["fingerprint unavailable"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_fingerprint_oserror_is_unavailable_not_raised(tmp_path):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_bench_env(tmp_path))
    runner = _hw_runner()
    runner.raise_on("cli:rig fingerprint", FileNotFoundError("no such tool"))
    assert _verify(m, inst, runner) == ["fingerprint unavailable"]


# ---------------------------------------------------------------- l2／l3：state.json 污染（裁決 8）


def _hw_with_state(tmp_path: Path, content: str | bytes | None) -> tuple[Any, Any]:
    m = _hw(tmp_path)
    env = _bench_env(tmp_path)
    if content is not None:
        path = Path(env["SERIALWRAP_STATE_DIR"]) / "state.json"
        path.write_bytes(content if isinstance(content, bytes) else content.encode("utf-8"))
    return m, _fresh(m, tmp_path, base_env=env)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_state_missing_is_clean(tmp_path):
    m, inst = _hw_with_state(tmp_path, None)
    assert _verify(m, inst, _hw_runner()) == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_state_directory_is_unreadable(tmp_path):
    m, inst = _hw_with_state(tmp_path, None)
    (Path(inst.env["SERIALWRAP_STATE_DIR"]) / "state.json").mkdir()
    assert _verify(m, inst, _hw_runner()) == ["state unreadable"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("bindings", [
    {"COM0": {"device": "/tmp/fake-ttyUSB"}},
    {"COM0": {"device": "C:\\Users\\x\\AppData\\Local\\Temp\\sw-pytest-iso-abc\\by-id\\dev"}},
    {"COM0": {"device": "C:\\Windows\\TEMP\\sw-ab-1\\tty"}},
], ids=["posix-tmp", "windows-pytest-iso", "windows-temp"])
def test_hardware_state_polluted(tmp_path, bindings):
    m, inst = _hw_with_state(tmp_path, json.dumps({"bindings": bindings}))
    assert _verify(m, inst, _hw_runner()) == ["state polluted"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    "leaf, expected",
    [("/tmp/x", ["state polluted"]), ("COM0", [])],
    ids=["polluted-leaf", "clean-leaf"],
)
def test_hardware_state_600_nested_arrays_are_fully_checked(tmp_path, leaf, expected):
    raw = '{"bindings":{"COM0":' + "[" * 600 + json.dumps(leaf) + "]" * 600 + "}}"
    json.loads(raw)  # 確認輸入可由 JSON parser 解析，測的是走訪而非解析錯誤。
    m, inst = _hw_with_state(tmp_path, raw)

    assert _verify(m, inst, _hw_runner()) == expected


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_state_deep_mapping_key_is_checked(tmp_path):
    raw = '{"bindings":{"COM0":' + '{"nested":' * 600 + '{"/tmp/x":"COM0"}' + "}" * 600 + "}}"
    json.loads(raw)  # 確認深層 dict 輸入有效，並將污染字串放在 mapping key。
    m, inst = _hw_with_state(tmp_path, raw)

    assert _verify(m, inst, _hw_runner()) == ["state polluted"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_state_unexpected_pollution_walk_error_is_unreadable(tmp_path, monkeypatch):
    m, inst = _hw_with_state(tmp_path, json.dumps({"bindings": {"COM0": "COM0"}}))
    dut = _dut()

    def fail_walk(value: Any) -> bool:
        raise RuntimeError("injected unexpected traversal error")

    monkeypatch.setattr(dut, "_has_pollution_sentinel", fail_walk)

    assert _verify(m, inst, _hw_runner()) == ["state unreadable"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_state_real_bindings_are_clean(tmp_path):
    m, inst = _hw_with_state(tmp_path, json.dumps({"bindings": {"COM0": {"device": "/dev/serial/by-id/usb-FTDI"}}}))
    assert _verify(m, inst, _hw_runner()) == []


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("content", ["{", "[]", '{"bindings": []}', b"\xff\xfe"],
                         ids=["truncated", "not-object", "bindings-not-object", "not-utf8"])
def test_hardware_state_unreadable_is_violation(tmp_path, content):
    m, inst = _hw_with_state(tmp_path, content)
    assert _verify(m, inst, _hw_runner()) == ["state unreadable"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_state_dir_keyword_overrides_env(tmp_path):
    """裁決 8：路徑取該側 testbed 的 state_dir（由呼叫端以 state_dir 傳入），優先於 inst.env。"""
    m, inst = _hw_with_state(tmp_path, None)
    testbed_state = tmp_path / "testbed-state"
    testbed_state.mkdir()
    (testbed_state / "state.json").write_text(json.dumps({"bindings": {"COM0": "/tmp/x"}}), encoding="utf-8")
    assert _verify(m, inst, _hw_runner(), state_dir=testbed_state) == ["state polluted"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_state_dir_unknown_is_violation(tmp_path):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env={})
    assert "SERIALWRAP_STATE_DIR" not in inst.env and "XDG_STATE_HOME" not in inst.env and "HOME" not in inst.env
    assert _verify(m, inst, _hw_runner()) == ["state dir unknown"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("error_type", [PermissionError, NotADirectoryError], ids=["permission", "not-directory"])
def test_hardware_state_lookup_error_is_unreadable(tmp_path, monkeypatch, error_type):
    m, inst = _hw_with_state(tmp_path, None)
    dut = _dut()
    state_path = Path(inst.env["SERIALWRAP_STATE_DIR"]) / "state.json"
    _inject_os_error(monkeypatch, dut, "lstat", state_path, error_type)
    assert _verify(m, inst, _hw_runner()) == ["state unreadable"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("error_type", [PermissionError, NotADirectoryError], ids=["permission", "not-directory"])
def test_l15_state_lookup_error_is_unreadable(tmp_path, monkeypatch, error_type, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    state_path = inst.root / "state" / "state.json"
    _inject_os_error(monkeypatch, _dut(), "lstat", state_path, error_type)
    assert _verify(m, inst) == ["state unreadable"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("error_type", [PermissionError, NotADirectoryError], ids=["permission", "not-directory"])
def test_l15_wal_root_scan_error_is_unreadable(tmp_path, monkeypatch, error_type, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    _inject_os_error(monkeypatch, _dut(), "scandir", inst.root / "wal", error_type)
    assert _verify(m, inst) == ["wal unreadable"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("error_type", [PermissionError, NotADirectoryError], ids=["permission", "not-directory"])
def test_l15_wal_child_scan_error_is_unreadable(tmp_path, monkeypatch, error_type, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    child = inst.root / "wal" / "nested"
    child.mkdir()
    _inject_os_error(monkeypatch, _dut(), "scandir", child, error_type)
    assert _verify(m, inst) == ["wal unreadable"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("error_type", [PermissionError, NotADirectoryError], ids=["permission", "not-directory"])
def test_l15_run_dir_scan_error_is_unreadable(tmp_path, monkeypatch, error_type, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    run_dir = Path(inst.env["SERIALWRAP_RUN_DIR"])
    _inject_os_error(monkeypatch, _dut(), "scandir", run_dir, error_type)
    assert _verify(m, inst) == ["run dir unreadable"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_state_directory_without_file_is_clean(tmp_path):
    m, inst = _hw_with_state(tmp_path, None)
    state_dir = Path(inst.env["SERIALWRAP_STATE_DIR"])
    assert state_dir.is_dir() and not (state_dir / "state.json").exists()
    assert _verify(m, inst, _hw_runner()) == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_clean_violations_keep_state_wal_run_order(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    (inst.root / "state" / "state.json").write_text("{}", encoding="utf-8")
    (inst.root / "wal" / "leftover.wal").write_text("x", encoding="utf-8")
    (inst.root / "run" / "leftover.sock").write_text("x", encoding="utf-8")
    assert _verify(m, inst) == ["state.json present", "wal not empty", "run dir not empty"]


def _write_polluted_state(directory: Path) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    (directory / "state.json").write_text(
        '{"bindings":{"COM0":{"device":"/tmp/contaminated"}}}', encoding="utf-8")


def _home_env(home: Path) -> dict[str, str]:
    return {"HOME" if os.name == "posix" else "USERPROFILE": str(home)}


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    "source",
    ["keyword", "state-env", "xdg", "blank-state-env", "blank-keyword"],
    ids=["state-dir", "state-env", "xdg", "blank-state-fallback", "blank-keyword-fallback"],
)
def test_hardware_state_dir_sources_expand_home_and_fallback(tmp_path, source):
    home = tmp_path / "instance-home"
    env = _home_env(home)
    state_dir: str | None = None
    if source == "keyword":
        state_dir = "~/bench/state"
        polluted = home / "bench" / "state"
    elif source == "state-env":
        env["SERIALWRAP_STATE_DIR"] = "~/bench/state"
        polluted = home / "bench" / "state"
    elif source == "xdg":
        env["XDG_STATE_HOME"] = "~/xdg"
        polluted = home / "xdg" / "serialwrap"
    elif source == "blank-state-env":
        env.update({"SERIALWRAP_STATE_DIR": "   ", "XDG_STATE_HOME": "~/xdg"})
        polluted = home / "xdg" / "serialwrap"
    else:
        env["XDG_STATE_HOME"] = "~/xdg"
        polluted = home / "xdg" / "serialwrap"
        state_dir = "  "
    _write_polluted_state(polluted)
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=env)
    assert _verify(m, inst, _hw_runner(), state_dir=state_dir) == ["state polluted"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_state_dir_default_home_fallback_expands(tmp_path):
    home = tmp_path / "instance-home"
    _write_polluted_state(home / ".local" / "state" / "serialwrap")
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_home_env(home))
    assert _verify(m, inst, _hw_runner()) == ["state polluted"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    "state_dir, env",
    [
        ("~/bench/state", {}),
        ("~user/x", {"HOME": "/unused", "USERPROFILE": "/unused"}),
        ("state", {"HOME": "/unused", "USERPROFILE": "/unused"}),
    ],
    ids=["missing-home", "named-user", "relative"],
)
def test_hardware_state_dir_unsafe_expansion_is_unknown(tmp_path, state_dir, env):
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=env)
    assert _verify(m, inst, _hw_runner(), state_dir=state_dir) == ["state dir unknown"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_state_dir_uses_instance_env_not_outer_environment(tmp_path, monkeypatch):
    outer_home = tmp_path / "outer-home"
    instance_home = tmp_path / "instance-home"
    _write_polluted_state(outer_home / "bench" / "state")
    clean = instance_home / "bench" / "state"
    clean.mkdir(parents=True)
    monkeypatch.setenv("HOME", str(outer_home))
    monkeypatch.setenv("USERPROFILE", str(outer_home))
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env=_home_env(instance_home))
    assert _verify(m, inst, _hw_runner(), state_dir="~/bench/state") == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_windows_state_home_prefers_userprofile_and_ignores_home(tmp_path, monkeypatch):
    dut = _dut()
    userprofile = tmp_path / "userprofile"
    drive_home = tmp_path / "drive-home"
    home = tmp_path / "home-must-be-ignored"
    _write_polluted_state(userprofile / "bench" / "state")
    _write_polluted_state(userprofile / ".local" / "state" / "serialwrap")
    monkeypatch.setattr(dut, "os", type("WindowsOs", (), {"name": "nt", "path": os.path, "lstat": os.lstat})())
    env = {
        "USERPROFILE": str(userprofile),
        "HOMEDRIVE": str(drive_home),
        "HOMEPATH": "",
        "HOME": str(home),
    }
    assert dut._state_violation(env, "~/bench/state") == "state polluted"
    assert dut._state_violation(env, None) == "state polluted"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_windows_state_home_uses_homedrive_and_homepath_without_userprofile(tmp_path, monkeypatch):
    dut = _dut()
    drive_home = tmp_path / "drive-home"
    _write_polluted_state(drive_home / "bench" / "state")
    monkeypatch.setattr(dut, "os", type("WindowsOs", (), {"name": "nt", "path": os.path, "lstat": os.lstat})())
    env = {"HOMEDRIVE": str(drive_home), "HOMEPATH": "", "HOME": str(tmp_path / "ignored-home")}
    assert dut._state_violation(env, "~/bench/state") == "state polluted"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_windows_state_home_does_not_fall_back_to_home(tmp_path, monkeypatch):
    dut = _dut()
    home = tmp_path / "home-must-be-ignored"
    _write_polluted_state(home / "bench" / "state")
    monkeypatch.setattr(dut, "os", type("WindowsOs", (), {"name": "nt", "path": os.path, "lstat": os.lstat})())
    assert dut._state_violation({"HOME": str(home)}, "~/bench/state") == "state dir unknown"


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("key", ["serialwrap_state_dir", "Serialwrap_State_Dir"], ids=["lower", "mixed"])
def test_windows_state_dir_resolves_case_insensitive_state_key(tmp_path, monkeypatch, key):
    dut = _dut()
    polluted = tmp_path / "polluted-state"
    clean = tmp_path / "clean-xdg"
    _write_polluted_state(polluted)
    clean.mkdir()
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env={key: str(polluted), "XDG_STATE_HOME": str(clean)})
    _simulate_windows_host(monkeypatch, dut)

    assert _verify(m, inst, _hw_runner()) == ["state polluted"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_windows_state_dir_conflicting_case_variants_are_unknown(tmp_path, monkeypatch):
    dut = _dut()
    polluted = tmp_path / "polluted-state"
    clean = tmp_path / "clean-state"
    _write_polluted_state(polluted)
    clean.mkdir()
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env={
        "SERIALWRAP_STATE_DIR": str(clean), "serialwrap_state_dir": str(polluted),
        "XDG_STATE_HOME": str(clean.parent),
    })
    _simulate_windows_host(monkeypatch, dut)

    assert _verify(m, inst, _hw_runner()) == ["state dir unknown"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_windows_state_dir_identical_case_variants_resolve_normally(tmp_path, monkeypatch):
    dut = _dut()
    clean = tmp_path / "clean-state"
    clean.mkdir()
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env={
        "SERIALWRAP_STATE_DIR": str(clean), "serialwrap_state_dir": str(clean),
    })
    _simulate_windows_host(monkeypatch, dut)

    assert _verify(m, inst, _hw_runner()) == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_windows_state_home_expands_lowercase_userprofile(tmp_path, monkeypatch):
    dut = _dut()
    home = tmp_path / "instance-home"
    _write_polluted_state(home / "bench" / "state")
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env={"userprofile": str(home)})
    _simulate_windows_host(monkeypatch, dut)

    assert _verify(m, inst, _hw_runner(), state_dir="~/bench/state") == ["state polluted"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_posix_state_dir_ignores_lowercase_windows_variant(tmp_path, monkeypatch):
    dut = _dut()
    polluted = tmp_path / "polluted-state"
    clean = tmp_path / "clean-state"
    _write_polluted_state(polluted)
    clean.mkdir()
    m = _hw(tmp_path)
    inst = _fresh(m, tmp_path, base_env={
        "serialwrap_state_dir": str(polluted), "SERIALWRAP_STATE_DIR": str(clean),
    })
    monkeypatch.setattr(dut, "os", type("PosixOs", (), {"name": "posix", "path": os.path, "lstat": os.lstat})())

    assert _verify(m, inst, _hw_runner()) == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_side_env_replaces_case_insensitive_managed_keys():
    env = _dut().side_env({"sw_stage3_side": "X", "Sw_Stage3_Round": "99", "KEEP": "yes", "keep": "also"},
                          side="B", round=2)
    assert env["SW_STAGE3_SIDE"] == "B"
    assert env["SW_STAGE3_ROUND"] == "2"
    folded = [key.casefold() for key in env]
    duplicates = {key for key in folded if folded.count(key) > 1}
    assert duplicates == {"keep"}   # 外層未管理的大小寫變體原樣保留。
    assert [key for key in env if key.casefold() == "sw_stage3_side".casefold()] == ["SW_STAGE3_SIDE"]
    assert [key for key in env if key.casefold() == "sw_stage3_round".casefold()] == ["SW_STAGE3_ROUND"]
    assert env["KEEP"] == "yes" and env["keep"] == "also"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_case_insensitive_serialwrap_filter_and_replacement(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path, base_env={
        "serialwrap_test_kill_after_save": "inherited",
        "Serialwrap_Tcp_Port": "12345",
        "serialwrap_config": "/outer/config.yaml",
        "serialwrap_state_dir": "/outer/state",
        "sw_stage3_side": "X",
    })
    instances.append(inst)
    assert not any(key.casefold() in {
        "serialwrap_test_kill_after_save", "serialwrap_tcp_port", "serialwrap_config",
    } for key in inst.env)
    state_keys = [key for key in inst.env if key.casefold() == "serialwrap_state_dir"]
    assert state_keys == ["SERIALWRAP_STATE_DIR"]
    assert inst.env[state_keys[0]] == str(inst.root / "state")
    side_keys = [key for key in inst.env if key.casefold() == "sw_stage3_side"]
    assert side_keys == ["SW_STAGE3_SIDE"] and inst.env[side_keys[0]] == "A"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_hardware_case_insensitive_popped_and_set_keys(tmp_path):
    m = _hw(tmp_path)
    state_dir = tmp_path / "bench-state"
    state_dir.mkdir()
    env = _fresh(m, tmp_path, base_env={
        "serialwrap_endpoint": "tcp://wrong",
        "Serialwrap_Test_Device_Allowlist": "COM9",
        "sw_stage3_side": "X",
        "sw_stage3_round": "999",
        "serialwrap_cli_exe": "/wrong/cli",
        "serialwrap_daemon_exe": "/wrong/daemon",
        "serialwrap_ab_label": "wrong-label",
        "SERIALWRAP_STATE_DIR": str(state_dir),
    }).env
    assert not any(key.casefold() in {"serialwrap_endpoint", "serialwrap_test_device_allowlist"} for key in env)
    for key, expected in {
        "SW_STAGE3_SIDE": "A",
        "SW_STAGE3_ROUND": "1",
        "SERIALWRAP_CLI_EXE": str(m.sides[0].cli_exe),
        "SERIALWRAP_DAEMON_EXE": str(m.sides[0].daemon_exe),
    }.items():
        matches = [name for name in env if name.casefold() == key.casefold()]
        assert matches == [key]
        assert env[matches[0]] == expected
    label_keys = [key for key in env if key.casefold() == "serialwrap_ab_label"]
    assert label_keys == ["SERIALWRAP_AB_LABEL"]
    assert env["SERIALWRAP_STATE_DIR"] == str(state_dir)


# ---------------------------------------------------------------- 黑箱邊界（T4 R3-05 的教訓）


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_dut_state_has_no_product_import():
    sources = [Path(_dut().__file__),
               REPO_ROOT / "tests" / "test_stage3_dut_state.py",
               REPO_ROOT / "tests" / "test_stage3_dut_state_posix.py",
               REPO_ROOT / "tests" / "test_stage3_dut_state_posix_process.py"]
    for path in sources:
        tree = ast.parse(path.read_text(encoding="utf-8"))
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                assert not any(a.name.split(".")[0] == "sw_core" for a in node.names), path
            if isinstance(node, ast.ImportFrom):
                assert (node.module or "").split(".")[0] != "sw_core", path
            if isinstance(node, ast.Constant) and isinstance(node.value, str):
                assert not re.search(r"\b(?:import|from)\s+sw_core\b", node.value), path


# ---------------------------------------------------------------- R7-03：RUN_DIR 的 dev/ 僅允許為空真目錄


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_empty_real_dev_directory_is_allowed(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    (Path(inst.env["SERIALWRAP_RUN_DIR"]) / "dev").mkdir()
    assert _verify(m, inst) == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_dev_stale_file_is_not_allowed(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    dev = Path(inst.env["SERIALWRAP_RUN_DIR"]) / "dev"
    dev.mkdir()
    (dev / "stale").write_text("stale", encoding="utf-8")
    assert _verify(m, inst) == ["run dir not empty"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_l15_dev_empty_child_directory_is_not_allowed(tmp_path, instances):
    m = _load(tmp_path)
    inst = _fresh(m, tmp_path)
    instances.append(inst)
    (Path(inst.env["SERIALWRAP_RUN_DIR"]) / "dev" / "child").mkdir(parents=True)
    assert _verify(m, inst) == ["run dir not empty"]
