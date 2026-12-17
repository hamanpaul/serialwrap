# tests/test_stage3_instance_roots_producer.py
"""Stage 3 N1a：非 bridge runner 的實例根產生端（design-newwork §2.2 N1a-10、§2.3 的 NP 三列）。

產生端把 harness 自建的暫存根宣告在 ``source/instance-roots.json``（``stage3-instance-roots.v1``）：

- adapter 以 ``--basetemp <暫存目錄>`` 指定 basetemp，label 為 ``basetemp``；
- 測試期間經登記 helper（``bb_harness.register_instance_root(path, kind)``）加入的根，label 為
  ``<種類>-<登記序號>``（``iso-0``、``p7-0``、``p8-0``、``s21-0``…；序號依種類各自自 0 起算，依測試碼的執行順序）；
- 只有設了環境變數 ``SW_STAGE3_INSTANCE_ROOTS=<run>/source/instance-roots.json`` 才寫檔（在 pytest session 結束時）；
  未設時任何行為都不變。

與 5B-2 的 ``tests/test_stage3_suites_blackbox_producers.py`` 同一套做法：每個情境都是子程序 pytest，子程序的
conftest 以路徑載入 ``tests/resource_report_plugin.py``（與 ``tests/contract_blackbox/conftest.py`` 的載入方式相同），
子程序測試本體 import ``bb_harness`` 等黑箱 helper。本檔不啟動 daemon、PTY 或 docker，也不實跑任何
``tests/contract_blackbox/`` 測試（只 import 它們的 helper 模組）。

本檔假設（見回報 SPEC-GAPS）：寫檔者與 CLI 觀測的 flush 同處，也就是 ``resource_report_plugin.py`` 的
``pytest_sessionfinish``（設計 §2.4 寫「conftest 或 plugin」，並註明位置與 5B-2 相同）。
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

pytestmark = [pytest.mark.core_portable, pytest.mark.process_rpc]

REPO_ROOT = Path(__file__).resolve().parents[1]
PLUGIN_PATH = REPO_ROOT / "tests" / "resource_report_plugin.py"

ROOTS_ENV = "SW_STAGE3_INSTANCE_ROOTS"
PARTS_ENV = "SW_STAGE3_INSTANCE_ROOTS_PARTS"
REPORT_ENV = "SW_RESOURCE_REPORT"
SCHEMA_VERSION = "stage3-instance-roots.v1"
_LABEL_RE = re.compile(r"^[a-z][a-z0-9_-]{0,31}$")

# 子程序一律由乾淨 env 起算：外層（例如 Windows CI 或 A/B 執行）已設的 Stage 3／報告 env 不得穿透，
# 否則巢狀 pytest 會寫到外層的檔案或刪掉外層報告。
_SCRUBBED_ENV = (
    ROOTS_ENV, PARTS_ENV, REPORT_ENV, "SW_STAGE3_RUN_CONTEXT", "SW_STAGE3_CLI_LOG", "SW_AB_CONFIGLOG", "PYTHONPATH",
    "SERIALWRAP_CLI_EXE", "SERIALWRAP_DAEMON_EXE", "SERIALWRAP_AB_LABEL", "SW_BASELINE_PYTHON",
    "SW_P7_SOCKET", "SW_BUNDLE",
)


def _clean_env(**extra: str) -> dict[str, str]:
    env = dict(os.environ)
    for key in _SCRUBBED_ENV:
        env.pop(key, None)
    env.update(extra)
    return env


_CHILD_CONFTEST = '''\
import importlib.util
import sys


def pytest_configure(config):
    # 與 tests/contract_blackbox/conftest.py 相同：以路徑載入 plugin，再以具名 plugin 註冊。
    spec = importlib.util.spec_from_file_location("resource_report_plugin", {plugin!r})
    mod = importlib.util.module_from_spec(spec)
    sys.modules["resource_report_plugin"] = mod
    spec.loader.exec_module(mod)
    config.pluginmanager.register(mod, "sw_resource_report")
'''

# 測試內呼叫兩次 isolated_env；路徑由外層經 env 指定（絕對、已正規化），讓外層能比對精確路徑。
_CHILD_ISO_TESTS = '''\
import os
import sys
from pathlib import Path

ROOT = Path(os.environ["SW_TEST_REPO"])
sys.path[:0] = [str(ROOT / "tests"), str(ROOT / "tests" / "contract_blackbox")]
import bb_harness  # noqa: E402


def test_two_isolated_envs():
    for key in ("SW_TEST_ISO_A", "SW_TEST_ISO_B"):
        bb_harness.isolated_env(Path(os.environ[key]))
'''

# 以替身 driver 走 bb_p7／p8_fixtures／slice21 harness 各自「建暫存根」的路徑：P7Rig 與 SwEnv 的建構子、
# slice21 的 start_daemon（FakeTarget 換成不開 PTY 的替身、daemon 換成立即結束的行程，所以只會走到
# 「建 sw21- 根、isolated_env、起行程、發現行程已結束」就拋 DaemonStartError）。不啟動任何 daemon。
_CHILD_SHARED_TESTS = '''\
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

import pytest

ROOT = Path(os.environ["SW_TEST_REPO"])
sys.path[:0] = [str(ROOT / "tests"), str(ROOT / "tests" / "contract_blackbox")]


class _NoPtyTarget:
    def start(self, by_id_dir, name):
        link = Path(by_id_dir) / name
        link.parent.mkdir(parents=True, exist_ok=True)
        return link

    def stop(self):
        return None


def test_shared_fixtures_create_roots(monkeypatch):
    base = Path(os.environ["SW_TEST_BASE"])
    created = []
    real_mkdtemp = tempfile.mkdtemp

    def spy(*args, **kwargs):
        path = real_mkdtemp(*args, **kwargs)
        prefix = kwargs.get("prefix", args[1] if len(args) > 1 else "")
        created.append({"prefix": prefix, "path": path})
        return path

    monkeypatch.setattr(tempfile, "mkdtemp", spy)
    try:
        import p8_fixtures
        from bb_p7 import P7Rig
        from slice21 import harness as s21

        monkeypatch.setattr(s21, "_make_target", lambda workdir, **kwargs: _NoPtyTarget())
        P7Rig(base / "p7")
        p8_fixtures.SwEnv(base / "p8")
        with pytest.raises(s21.DaemonStartError):
            s21.start_daemon(
                base / "s21",
                daemon=[sys.executable, "-c", "import sys; sys.exit(3)"],
                cli=[sys.executable, "-c", "pass"],
                ready_timeout=30.0,
            )
    finally:
        Path(os.environ["SW_TEST_OUT"]).write_text(json.dumps(created), encoding="utf-8")
        for item in created:
            shutil.rmtree(item["path"], ignore_errors=True)
'''


def _make_child(root: Path, test_source: str) -> Path:
    """暫存目錄內的最小 pytest 專案（conftest 以路徑掛上 plugin）；回傳目錄。"""
    root.mkdir(parents=True, exist_ok=True)
    (root / "pytest.ini").write_text("[pytest]\n", encoding="utf-8")
    (root / "conftest.py").write_text(_CHILD_CONFTEST.format(plugin=str(PLUGIN_PATH)), encoding="utf-8")
    (root / "test_roots.py").write_text(test_source, encoding="utf-8")
    return root


def _run_child(child: Path, *, basetemp: Path, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    argv = [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", f"--basetemp={basetemp}", "test_roots.py"]
    return subprocess.run(argv, cwd=str(child), env=env, capture_output=True, text=True, timeout=300, check=False)


def _real(path: Path) -> Path:
    """絕對、已正規化的路徑（不含 ``..``、符號連結已解開）。"""
    return Path(os.path.realpath(path))


def _load_roots(path: Path) -> tuple[bytes, dict[str, Any]]:
    assert path.is_file(), "設了 SW_STAGE3_INSTANCE_ROOTS，pytest session 結束時必須寫出 roots 檔"
    raw = path.read_bytes()
    document = json.loads(raw.decode("utf-8"))
    assert isinstance(document, dict)
    return raw, document


def _check_document(raw: bytes, document: dict[str, Any]) -> list[dict[str, str]]:
    """N1a-2、N1a-3 的格式：schema_version、roots、label 正規式、路徑為絕對；檔尾為單一 LF。"""
    assert raw.endswith(b"\n") and not raw.endswith(b"\r\n") and b"\r" not in raw
    assert set(document) == {"schema_version", "roots"}
    assert document["schema_version"] == SCHEMA_VERSION
    roots = document["roots"]
    assert isinstance(roots, list)
    for root in roots:
        assert set(root) == {"label", "path"}, root
        assert _LABEL_RE.fullmatch(root["label"]), root
        assert os.path.isabs(root["path"]), root
    assert len({root["label"] for root in roots}) == len(roots), "同一 run 內 label 不得重複"
    assert len({root["path"] for root in roots}) == len(roots), "同一 run 內 path 不得重複"
    return roots


def test_instance_roots_written_in_registration_order(tmp_path: Path):
    """子程序 pytest 設 env；測試內呼叫兩次 isolated_env → roots 依序為 basetemp、iso-0、iso-1。"""
    child = _make_child(tmp_path / "child", _CHILD_ISO_TESTS)
    iso_a = _real(tmp_path / "iso-a")
    iso_b = _real(tmp_path / "iso-b")
    basetemp = _real(tmp_path / "basetemp")
    roots_file = tmp_path / "run" / "source" / "instance-roots.json"
    roots_file.parent.mkdir(parents=True)

    result = _run_child(child, basetemp=basetemp, env=_clean_env(**{
        ROOTS_ENV: str(roots_file), REPORT_ENV: str(tmp_path / "out" / "l1-results.json"),
        "SW_TEST_REPO": str(REPO_ROOT), "SW_TEST_ISO_A": str(iso_a), "SW_TEST_ISO_B": str(iso_b),
    }))

    assert result.returncode == 0, result.stdout + result.stderr
    raw, document = _load_roots(roots_file)
    roots = _check_document(raw, document)
    assert [root["label"] for root in roots] == ["basetemp", "iso-0", "iso-1"]
    assert [root["path"] for root in roots] == [str(basetemp), str(iso_a), str(iso_b)]


def test_instance_roots_absent_without_env(tmp_path: Path):
    """未設 env：不建檔，報告與現行相同（設 env 的報告逐欄相同）；先證明設了 env 會建檔，避免空洞成立。"""
    child = _make_child(tmp_path / "child", _CHILD_ISO_TESTS)
    iso_a = _real(tmp_path / "iso-a")
    iso_b = _real(tmp_path / "iso-b")
    basetemp = _real(tmp_path / "basetemp")
    roots_file = tmp_path / "run" / "source" / "instance-roots.json"
    extra = {"SW_TEST_REPO": str(REPO_ROOT), "SW_TEST_ISO_A": str(iso_a), "SW_TEST_ISO_B": str(iso_b)}

    plain_report = tmp_path / "plain" / "l1-results.json"
    plain = _run_child(child, basetemp=basetemp, env=_clean_env(**{REPORT_ENV: str(plain_report), **extra}))
    assert plain.returncode == 0, plain.stdout + plain.stderr
    assert not roots_file.exists()
    assert list(tmp_path.rglob("instance-roots.json")) == [], "未設 env 時不得在任何位置建立 roots 檔"
    plain_data = json.loads(plain_report.read_text(encoding="utf-8"))
    assert plain_data["finished"] is True and plain_data["exit_code"] == 0

    roots_file.parent.mkdir(parents=True)
    with_report = tmp_path / "with-env" / "l1-results.json"
    with_env = _run_child(child, basetemp=basetemp, env=_clean_env(
        **{REPORT_ENV: str(with_report), ROOTS_ENV: str(roots_file), **extra}))
    assert with_env.returncode == 0, with_env.stdout + with_env.stderr
    # 沒有這個前提，下面的「報告相同」在功能不存在時會空洞地成立。
    raw, document = _load_roots(roots_file)
    assert [root["label"] for root in _check_document(raw, document)] == ["basetemp", "iso-0", "iso-1"]

    with_data = json.loads(with_report.read_text(encoding="utf-8"))
    assert with_env.returncode == plain.returncode
    assert with_data == plain_data, "設 env 不得改變 L1 報告"


def test_instance_roots_shared_fixtures_register(tmp_path: Path):
    """替身 driver 走 bb_p7、p8_fixtures、slice21 harness 建根的路徑 → 依序登記為 p7-0、p8-0、s21-0。

    平台差異（本檔整檔 ``core_portable``，原生 Windows 也要跑、不得以 SKIP 避開）：``bb_p7.P7Rig`` 在兩個平台都建
    ``swp7-`` 短根；``p8_fixtures.SwEnv`` 與 slice21 ``start_daemon`` 在 POSIX 才建 ``swp8-``／``sw21-``（AF_UNIX
    路徑上限），``os.name == "nt"`` 走 TCP loopback、不建這兩個目錄。所以只斷言「實際建立的根」都被登記、沒建的不得有
    宣告；``basetemp`` 與三個 ``iso-*`` 的順序與路徑兩個平台都一樣。
    """
    child = _make_child(tmp_path / "child", _CHILD_SHARED_TESTS)
    base = _real(tmp_path / "base")
    basetemp = _real(tmp_path / "basetemp")
    out = tmp_path / "created.json"
    roots_file = tmp_path / "run" / "source" / "instance-roots.json"
    roots_file.parent.mkdir(parents=True)

    result = _run_child(child, basetemp=basetemp, env=_clean_env(**{
        ROOTS_ENV: str(roots_file), REPORT_ENV: str(tmp_path / "out" / "l1-results.json"),
        "SW_TEST_REPO": str(REPO_ROOT), "SW_TEST_BASE": str(base), "SW_TEST_OUT": str(out),
    }))

    assert result.returncode == 0, result.stdout + result.stderr
    created = json.loads(out.read_text(encoding="utf-8"))
    by_prefix: dict[str, list[str]] = {}
    for item in created:
        by_prefix.setdefault(item["prefix"], []).append(item["path"])
    # POSIX：三個共用 fixture 各建一個短路徑根（AF_UNIX 路徑上限，socket 不放在隔離根下）；
    # 原生 Windows：只有 P7Rig 建 swp7-，SwEnv 與 slice21 走 TCP、不建 swp8-／sw21-。
    on_windows = os.name == "nt"
    expected_short = [("swp7-", "p7-0")] if on_windows else [("swp7-", "p7-0"), ("swp8-", "p8-0"), ("sw21-", "s21-0")]
    for prefix in ("swp7-", "swp8-", "sw21-"):
        want = 1 if prefix in dict(expected_short) else 0
        assert len(by_prefix.get(prefix, [])) == want, (prefix, want, created)

    raw, document = _load_roots(roots_file)
    roots = _check_document(raw, document)
    labels = [root["label"] for root in roots]
    paths = dict(zip(labels, (root["path"] for root in roots)))
    # 這三個 rig 的建構也會呼叫 isolated_env，所以其間夾有 iso-N；只比對非 iso 的標籤與順序。
    short_labels = [label for _prefix, label in expected_short]
    assert [label for label in labels if not label.startswith("iso-")] == ["basetemp", *short_labels]
    assert [labels.index(label) for label in short_labels] == sorted(labels.index(label) for label in short_labels)
    for prefix, label in expected_short:
        assert paths[label] == by_prefix[prefix][0], (prefix, label)
    if on_windows:
        # 沒建的根不得憑空宣告（N1a-11：沒有登記到的路徑照原樣比較）。
        assert "p8-0" not in labels and "s21-0" not in labels, labels
    iso = [root for root in roots if root["label"].startswith("iso-")]
    assert [root["label"] for root in iso] == ["iso-0", "iso-1", "iso-2"]
    assert [root["path"] for root in iso] == [str(base / "p7" / "env"), str(base / "p8"), str(base / "s21")]


# ---------------------------------------------------------------------------
# 補強（實作時自查補列）：同一路徑只登記一次、未設 env 時完全不動作、不合法的 kind 在設了 env 時才拒收。
# ---------------------------------------------------------------------------

_CHILD_DEDUPE_TESTS = '''\
import os
import sys
from pathlib import Path

ROOT = Path(os.environ["SW_TEST_REPO"])
sys.path[:0] = [str(ROOT / "tests"), str(ROOT / "tests" / "contract_blackbox")]
import bb_harness  # noqa: E402


def test_same_root_registered_once():
    a = Path(os.environ["SW_TEST_ISO_A"])
    b = Path(os.environ["SW_TEST_ISO_B"])
    bb_harness.isolated_env(a)      # 例：prepare_root 之後 start_daemon(reuse_dirs=True) 會對同一個根再呼叫一次
    bb_harness.isolated_env(a)
    bb_harness.isolated_env(b)
    assert bb_harness.register_instance_root(a, "iso") == "iso-0"
    assert bb_harness.register_instance_root(os.path.join(str(a), "."), "p7") == "iso-0"   # 正規化後同一路徑
    assert bb_harness.register_instance_root(b, "p8") == "iso-1"
'''

_CHILD_NOOP_TESTS = '''\
import os
import sys
from pathlib import Path

ROOT = Path(os.environ["SW_TEST_REPO"])
sys.path[:0] = [str(ROOT / "tests"), str(ROOT / "tests" / "contract_blackbox")]
import bb_harness  # noqa: E402


def test_register_is_noop_without_env():
    assert "SW_STAGE3_INSTANCE_ROOTS" not in os.environ
    assert bb_harness.register_instance_root(Path(os.environ["SW_TEST_ISO_A"]), "iso") is None
    assert bb_harness.register_instance_root("relative/path", "BAD KIND!") is None   # 未設 env：連參數都不驗證
    bb_harness.isolated_env(Path(os.environ["SW_TEST_ISO_A"]))
    assert "sw_stage3_instance_roots" not in sys.modules, "未設 env 時不得載入登記表模組"
'''

_CHILD_BAD_KIND_TESTS = '''\
import os
import sys
from pathlib import Path

import pytest

ROOT = Path(os.environ["SW_TEST_REPO"])
sys.path[:0] = [str(ROOT / "tests"), str(ROOT / "tests" / "contract_blackbox")]
import bb_harness  # noqa: E402


@pytest.mark.parametrize("kind", ["Bad", "a-b", "1x", "", "x" * 40])
def test_bad_kind_rejected(kind):
    with pytest.raises(ValueError):
        bb_harness.register_instance_root(Path(os.environ["SW_TEST_ISO_A"]), kind)
'''


def _child_env(tmp_path: Path, **extra: str) -> dict[str, str]:
    return _clean_env(**{
        "SW_TEST_REPO": str(REPO_ROOT), "SW_TEST_ISO_A": str(_real(tmp_path / "iso-a")),
        "SW_TEST_ISO_B": str(_real(tmp_path / "iso-b")), **extra,
    })


def test_instance_roots_same_path_registered_once(tmp_path: Path):
    child = _make_child(tmp_path / "child", _CHILD_DEDUPE_TESTS)
    roots_file = tmp_path / "run" / "source" / "instance-roots.json"
    roots_file.parent.mkdir(parents=True)

    result = _run_child(child, basetemp=_real(tmp_path / "basetemp"), env=_child_env(
        tmp_path, **{ROOTS_ENV: str(roots_file), REPORT_ENV: str(tmp_path / "out" / "l1-results.json")}))

    assert result.returncode == 0, result.stdout + result.stderr
    raw, document = _load_roots(roots_file)
    roots = _check_document(raw, document)
    assert [root["label"] for root in roots] == ["basetemp", "iso-0", "iso-1"]
    assert [root["path"] for root in roots[1:]] == [str(_real(tmp_path / "iso-a")), str(_real(tmp_path / "iso-b"))]


def test_instance_roots_register_is_noop_without_env(tmp_path: Path):
    child = _make_child(tmp_path / "child", _CHILD_NOOP_TESTS)

    result = _run_child(child, basetemp=_real(tmp_path / "basetemp"), env=_child_env(
        tmp_path, **{REPORT_ENV: str(tmp_path / "out" / "l1-results.json")}))

    assert result.returncode == 0, result.stdout + result.stderr
    assert list(tmp_path.rglob("instance-roots.json")) == []


def test_instance_roots_bad_kind_rejected_when_enabled(tmp_path: Path):
    child = _make_child(tmp_path / "child", _CHILD_BAD_KIND_TESTS)
    roots_file = tmp_path / "run" / "source" / "instance-roots.json"
    roots_file.parent.mkdir(parents=True)

    result = _run_child(child, basetemp=_real(tmp_path / "basetemp"), env=_child_env(
        tmp_path, **{ROOTS_ENV: str(roots_file), REPORT_ENV: str(tmp_path / "out" / "l1-results.json")}))

    assert result.returncode == 0, result.stdout + result.stderr
    raw, document = _load_roots(roots_file)
    assert [root["label"] for root in _check_document(raw, document)] == ["basetemp"]


# ---------------------------------------------------------------------------
# 第 2 輪（STAGE3-fbb805e-2）：巢狀 pytest。``bb_l15.run_nodeid_in_pidns`` 會把 env 傳進子 pytest（子行程一樣載入
# plugin、一樣設了 SW_STAGE3_INSTANCE_ROOTS），子 session 結束時不得被外層 session 的覆寫蓋掉：外層是唯一寫目標檔的人，
# 子 session 各寫自己的 part 檔，外層結束時按啟動順序合併（label 依種類接續外層計數、同一路徑只留第一次）。
# 巢狀行程皆為前景、循序：外層測試以 subprocess.run 阻塞等待子 pytest，同一時間只有一條在跑測試。
# ---------------------------------------------------------------------------

_CHILD_NESTED_INNER_TESTS = '''\
import os
import sys
from pathlib import Path

ROOT = Path(os.environ["SW_TEST_REPO"])
sys.path[:0] = [str(ROOT / "tests"), str(ROOT / "tests" / "contract_blackbox")]
import bb_harness  # noqa: E402


def test_inner_two_isolated_envs():
    for key in ("SW_TEST_INNER_ISO_A", "SW_TEST_INNER_ISO_B"):
        bb_harness.isolated_env(Path(os.environ[key]))
'''

_CHILD_NESTED_OUTER_TESTS = '''\
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(os.environ["SW_TEST_REPO"])
sys.path[:0] = [str(ROOT / "tests"), str(ROOT / "tests" / "contract_blackbox")]
import bb_harness  # noqa: E402


def test_outer_runs_nested_pytest():
    bb_harness.isolated_env(Path(os.environ["SW_TEST_ISO_A"]))
    Path(os.environ["SW_TEST_PARTS_OUT"]).write_text(os.environ.get("SW_STAGE3_INSTANCE_ROOTS_PARTS", ""), encoding="utf-8")
    env = dict(os.environ)
    env.pop("SW_RESOURCE_REPORT", None)  # 與 bb_l15 相同：不覆寫外層的 L1 報告
    argv = [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider"]
    if os.environ.get("SW_TEST_INNER_BASETEMP"):
        argv.append("--basetemp=" + os.environ["SW_TEST_INNER_BASETEMP"])
    argv.append("test_roots.py")
    result = subprocess.run(argv, cwd=os.environ["SW_TEST_INNER_DIR"], env=env, capture_output=True, text=True, timeout=300)
    assert result.returncode == 0, result.stdout + result.stderr
'''

_CHILD_NESTED_TMP_PATH_TESTS = '''\
import os
from pathlib import Path


def test_inner_uses_default_basetemp(tmp_path):
    Path(os.environ["SW_TEST_INNER_OUT"]).write_text(str(tmp_path.parent), encoding="utf-8")
'''


def _run_nested(base: Path, *, inner_source: str = _CHILD_NESTED_INNER_TESTS, inner_basetemp: bool = True) -> dict[str, Any]:
    """外層 pytest session（有 ``--basetemp``、呼叫一次 ``isolated_env``）內再以阻塞的 subprocess 起一個巢狀 pytest。"""
    outer = _make_child(base / "outer", _CHILD_NESTED_OUTER_TESTS)
    inner = _make_child(base / "inner", inner_source)
    names = ("bt-outer", "bt-inner", "iso-outer", "iso-in-a", "iso-in-b")
    paths = {name: _real(base / name) for name in names}
    roots_file = base / "run" / "source" / "instance-roots.json"
    roots_file.parent.mkdir(parents=True)
    parts_out = base / "parts.txt"
    extra = {
        ROOTS_ENV: str(roots_file), REPORT_ENV: str(base / "out" / "l1-results.json"),
        "SW_TEST_REPO": str(REPO_ROOT), "SW_TEST_ISO_A": str(paths["iso-outer"]),
        "SW_TEST_INNER_ISO_A": str(paths["iso-in-a"]), "SW_TEST_INNER_ISO_B": str(paths["iso-in-b"]),
        "SW_TEST_INNER_DIR": str(inner), "SW_TEST_PARTS_OUT": str(parts_out),
        "SW_TEST_INNER_OUT": str(base / "inner-basetemp.txt"), "PYTEST_DEBUG_TEMPROOT": str(base / "temproot"),
    }
    if inner_basetemp:
        extra["SW_TEST_INNER_BASETEMP"] = str(paths["bt-inner"])
    (base / "temproot").mkdir()
    result = _run_child(outer, basetemp=paths["bt-outer"], env=_clean_env(**extra))
    assert result.returncode == 0, result.stdout + result.stderr
    raw, document = _load_roots(roots_file)
    return {"roots": _check_document(raw, document), "paths": paths, "parts_out": parts_out, "base": base}


def test_instance_roots_nested_pytest_merged(tmp_path: Path):
    """外層一次 isolated_env、巢狀 pytest 兩次 isolated_env：外層結束後根仍完整，且 A、B 兩次的 label 序列相同。"""
    runs = {side: _run_nested(tmp_path / side) for side in ("a", "b")}

    for side, run in runs.items():
        p = run["paths"]
        roots = run["roots"]
        # 外層的 basetemp、外層登記在前；巢狀 session 的根依啟動順序接在後面，label 依種類接續外層計數（iso-0 已被外層使用），
        # 巢狀的 basetemp 用獨立種類 child_basetemp，不與外層的 basetemp 衝突。
        assert [root["label"] for root in roots] == [
            "basetemp", "iso-0", "child_basetemp-0", "iso-1", "iso-2",
        ], (side, roots)
        assert [root["path"] for root in roots] == [
            str(p["bt-outer"]), str(p["iso-outer"]), str(p["bt-inner"]), str(p["iso-in-a"]), str(p["iso-in-b"]),
        ], side
        # part 檔的暫存目錄由外層宣告、結束時移除；外層測試執行當下 env 有指向它。
        parts_dir = run["parts_out"].read_text(encoding="utf-8")
        assert parts_dir, "外層 session 應在 env 宣告 part 檔目錄供巢狀行程繼承"
        assert not os.path.exists(parts_dir), "part 檔目錄在外層結束後必須移除"

    # 同一情境、不同路徑：label 序列相同（A/B 兩側 label 集合相同才可比，N1a-5），路徑各自不同。
    labels = {side: [root["label"] for root in run["roots"]] for side, run in runs.items()}
    assert labels["a"] == labels["b"]
    assert not {root["path"] for root in runs["a"]["roots"]} & {root["path"] for root in runs["b"]["roots"]}

    # 兩側觀測各含自己的所有根路徑 → 以各自的宣告根替換後完全相同（含巢狀 session 的根）。
    import yaml

    from tools.stage3.ab_diff import normalize_response

    rules = yaml.safe_load((REPO_ROOT / "contracts" / "ab_normalization.yaml").read_bytes())
    normalized = {}
    for side, run in runs.items():
        response = {root["label"]: f"{root['path']}/x" for root in run["roots"]}
        normalized[side] = normalize_response(
            response, rules=rules, instance_root="", roots=[(root["label"], root["path"]) for root in run["roots"]])
    assert normalized["a"] == normalized["b"]
    assert normalized["a"] == {label: f"<ROOT:{label}>/x" for label in labels["a"]}


def test_instance_roots_nested_default_basetemp_registered(tmp_path: Path):
    """巢狀 session 沒給 ``--basetemp`` 但用了 tmp_path：它實際使用的 basetemp 也要宣告（只讀已存在的，不為了宣告而建立）。"""
    run = _run_nested(tmp_path, inner_source=_CHILD_NESTED_TMP_PATH_TESTS, inner_basetemp=False)

    inner_basetemp = _real(Path((tmp_path / "inner-basetemp.txt").read_text(encoding="utf-8")))
    assert [(root["label"], root["path"]) for root in run["roots"]] == [
        ("basetemp", str(run["paths"]["bt-outer"])),
        ("iso-0", str(run["paths"]["iso-outer"])),
        ("child_basetemp-0", str(inner_basetemp)),
    ]


def test_instance_roots_stale_parts_env_is_ignored(tmp_path: Path):
    """env 殘留一個已不存在的 part 檔目錄（上一次異常結束留下）：當成外層 session，照常寫出目標檔。"""
    child = _make_child(tmp_path / "child", _CHILD_ISO_TESTS)
    roots_file = tmp_path / "run" / "source" / "instance-roots.json"
    roots_file.parent.mkdir(parents=True)
    iso_a = _real(tmp_path / "iso-a")
    iso_b = _real(tmp_path / "iso-b")
    basetemp = _real(tmp_path / "basetemp")

    result = _run_child(child, basetemp=basetemp, env=_clean_env(**{
        ROOTS_ENV: str(roots_file), PARTS_ENV: str(tmp_path / "gone"), REPORT_ENV: str(tmp_path / "out" / "l1-results.json"),
        "SW_TEST_REPO": str(REPO_ROOT), "SW_TEST_ISO_A": str(iso_a), "SW_TEST_ISO_B": str(iso_b),
    }))

    assert result.returncode == 0, result.stdout + result.stderr
    raw, document = _load_roots(roots_file)
    roots = _check_document(raw, document)
    assert [(root["label"], root["path"]) for root in roots] == [
        ("basetemp", str(basetemp)), ("iso-0", str(iso_a)), ("iso-1", str(iso_b)),
    ]
