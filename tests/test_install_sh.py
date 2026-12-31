"""OD-50：`install.sh` 改為安裝 Rust bundle（下載 GitHub release 並以 SHA256SUMS 驗證，或 `--bundle` 離線安裝）。

以假 bundle（`bin/serialwrap` 為記錄參數並回傳指定 rc 的腳本）驅動真正的 `install.sh`：
- `--bundle` 目錄／tar.gz 兩種離線來源；
- 經 `SERIALWRAP_RELEASE_BASE_URL` 指向本機 http.server 的下載、`--version` 與 latest（redirect）解析；
- SHA256 不符、SHA256SUMS 缺列時不執行 setup；
- 三項系統需求（x86_64、glibc ≥ 2.39、/usr/bin/python3.12）各自不符時 rc=2 且未執行 setup；python3.12 只有明確的退役包可免；
- setup rc 透傳、`--` 之後參數原樣轉交、舊 pipx 安裝處理（0.5.x 只提示，退役包在安裝成功後移除）、暫存目錄清除。
全部只連 127.0.0.1，不連外網。需求探測一律以環境變數覆寫成固定值，避免依賴 host 實際環境。
"""

from __future__ import annotations

import gzip
import hashlib
import http.server
import io
import json
import re
import lzma
import os
import shutil
import subprocess
import time
import tarfile
import threading
from pathlib import Path

import pytest

# 每個案例都以 bash 子行程執行 install.sh，部分另開本機 HTTP server。
pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

REPO = Path(__file__).resolve().parents[1]
INSTALL_SH = REPO / "install.sh"
CURRENT_VERSION = (REPO / "VERSION").read_text(encoding="utf-8").strip()
VERSION = "0.4.0"
TARBALL = f"serialwrap-{VERSION}-linux-x86_64.tar.gz"

FAKE_SETUP = """#!/usr/bin/env bash
# 假 bundle 入口：記錄收到的參數（每行一個）後回傳 FAKE_SETUP_RC
printf '%s\\n' "$@" > "$FAKE_SETUP_LOG"
echo '{"ok":true,"fake":true}'
exit "${FAKE_SETUP_RC:-0}"
"""

FAKE_PIPX = """#!/usr/bin/env bash
# 假 pipx：記錄呼叫並依 FAKE_PIPX_LIST 輸出 list --short
printf '%s\\n' "$*" >> "$FAKE_PIPX_LOG"
if [[ "$1" == list ]]; then
  printf '%s' "${FAKE_PIPX_LIST:-}"
fi
exit 0
"""


def _write_exec(path: Path, text: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    path.chmod(0o755)
    return path


def _make_bundle(root: Path) -> Path:
    """建立最小假 bundle：bin/serialwrap 與佔位的 versions/<版本>/。"""
    _write_exec(root / "bin" / "serialwrap", FAKE_SETUP)
    (root / "versions" / VERSION).mkdir(parents=True, exist_ok=True)
    (root / "versions" / VERSION / "release-manifest.json").write_text("{}\n", encoding="utf-8")
    return root


def _tar_bytes(bundle: Path, *, top: str | None) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tar:
        for path in sorted(bundle.rglob("*")):
            rel = path.relative_to(bundle).as_posix()
            tar.add(path, arcname=f"{top}/{rel}" if top else rel, recursive=False)
    return buf.getvalue()


class _Env:
    """單一案例的隔離環境：HOME、TMPDIR、假 pipx、需求探測覆寫與 setup 紀錄檔。"""

    def __init__(self, tmp: Path) -> None:
        self.tmp = tmp
        self.home = tmp / "home"
        self.home.mkdir()
        self.tmpdir = tmp / "tmpdir"
        self.tmpdir.mkdir()
        self.setup_log = tmp / "setup-args.txt"
        self.pipx_log = tmp / "pipx-calls.txt"
        self.stub_bin = tmp / "stub-bin"
        _write_exec(self.stub_bin / "pipx", FAKE_PIPX)
        self.python312 = _write_exec(tmp / "fake-python3.12", "#!/bin/sh\nexit 0\n")
        self.env = {
            "PATH": f"{self.stub_bin}:/usr/local/bin:/usr/bin:/bin",
            "HOME": str(self.home),
            "TMPDIR": str(self.tmpdir),
            "LANG": "C.UTF-8",
            "NO_PROXY": "127.0.0.1,localhost",
            "no_proxy": "127.0.0.1,localhost",
            "FAKE_SETUP_LOG": str(self.setup_log),
            "FAKE_PIPX_LOG": str(self.pipx_log),
            "SERIALWRAP_INSTALL_ARCH": "x86_64",
            "SERIALWRAP_INSTALL_GLIBC": "2.39",
            "SERIALWRAP_INSTALL_PYTHON312": str(self.python312),
        }

    def run(self, *args: str, **extra: str) -> subprocess.CompletedProcess[str]:
        return self.run_script(INSTALL_SH, *args, **extra)

    def run_script(self, script: Path, *args: str, **extra: str) -> subprocess.CompletedProcess[str]:
        env = dict(self.env)
        env.update(extra)
        return subprocess.run(["bash", str(script), *args], env=env, cwd=str(self.tmp),
                              capture_output=True, text=True, timeout=120)

    def setup_args(self) -> list[str] | None:
        if not self.setup_log.exists():
            return None
        return self.setup_log.read_text(encoding="utf-8").splitlines()

    def tmpdir_empty(self) -> bool:
        return not any(self.tmpdir.iterdir())


@pytest.fixture
def env(tmp_path):
    return _Env(tmp_path)


def _out(r: subprocess.CompletedProcess[str]) -> str:
    return r.stdout + r.stderr


# ---------- 本機 release server ----------

class _ReleaseServer:
    """模擬 https://github.com/<owner>/<repo>/releases：latest redirect、tag 頁與 download/<tag>/<檔名>。"""

    def __init__(self, latest: str | None = None) -> None:
        self.files: dict[str, bytes] = {}
        self.requests: list[str] = []
        self.latest = latest
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):  # noqa: N802 — http.server 介面
                outer.requests.append(self.path)
                if self.path == "/releases/latest" and outer.latest:
                    self.send_response(302)
                    self.send_header("Location", f"/releases/tag/{outer.latest}")
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                if outer.latest and self.path == f"/releases/tag/{outer.latest}":
                    body = b"<html>release page</html>"
                elif self.path in outer.files:
                    body = outer.files[self.path]
                else:
                    self.send_response(404)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):  # 不汙染 pytest 輸出
                pass

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)

    @property
    def base(self) -> str:
        return f"http://127.0.0.1:{self.httpd.server_address[1]}/releases"

    def publish(self, version: str, tarball: bytes, sums: str | None) -> None:
        prefix = f"/releases/download/v{version}"
        self.files[f"{prefix}/serialwrap-{version}-linux-x86_64.tar.gz"] = tarball
        if sums is not None:
            self.files[f"{prefix}/SHA256SUMS"] = sums.encode("utf-8")

    def publish_file(self, version: str, name: str, data: bytes) -> None:
        self.files[f"/releases/download/v{version}/{name}"] = data

    def asked(self, name: str) -> bool:
        return any(path.endswith(f"/{name}") for path in self.requests)

    def __enter__(self) -> "_ReleaseServer":
        self.thread.start()
        return self

    def __exit__(self, *exc) -> None:
        self.httpd.shutdown()
        self.httpd.server_close()


def _sums_for(name: str, data: bytes, *, extra: str = "") -> str:
    return f"{extra}{hashlib.sha256(data).hexdigest()}  {name}\n"


# ---------- 說明 ----------

def test_help_documents_usage_and_requirements(env):
    r = env.run("--help")
    assert r.returncode == 0, _out(r)
    for token in ("--version", "--bundle", "SERIALWRAP_RELEASE_BASE_URL", "x86_64", "2.39",
                  "/usr/bin/python3.12", "setup", "SHA256SUMS"):
        assert token in r.stdout, token
    assert env.setup_args() is None
    r2 = env.run("-h")
    assert r2.returncode == 0 and r2.stdout == r.stdout


# ---------- 離線：--bundle ----------

def test_bundle_directory_runs_setup_with_args(env, tmp_path):
    bundle = _make_bundle(tmp_path / "bundle")
    r = env.run("--bundle", str(bundle), "--user")
    assert r.returncode == 0, _out(r)
    assert env.setup_args() == ["setup", "--user"]
    assert env.tmpdir_empty()


@pytest.mark.parametrize("top", [None, f"serialwrap-{VERSION}-linux-x86_64"])
def test_bundle_tarball_is_extracted_then_setup(env, tmp_path, top):
    bundle = _make_bundle(tmp_path / "bundle")
    tarball = tmp_path / TARBALL
    tarball.write_bytes(_tar_bytes(bundle, top=top))
    r = env.run("--bundle", str(tarball), "--", "--on-demand")
    assert r.returncode == 0, _out(r)
    assert env.setup_args() == ["setup", "--on-demand"]
    assert env.tmpdir_empty(), list(env.tmpdir.iterdir())


def test_tarball_entry_not_executable_reports_tmpdir_hint(env, tmp_path):
    """解出的 bin/serialwrap 無法執行（例如 TMPDIR 掛載為 noexec）時明確提示改用 TMPDIR，不執行 setup。"""
    bundle = _make_bundle(tmp_path / "bundle")
    (bundle / "bin" / "serialwrap").chmod(0o644)
    tarball = tmp_path / TARBALL
    tarball.write_bytes(_tar_bytes(bundle, top=None))
    r = env.run("--bundle", str(tarball))
    assert r.returncode == 2, _out(r)
    assert "TMPDIR" in r.stderr
    assert env.setup_args() is None
    assert env.tmpdir_empty()


def test_bundle_without_entry_fails_before_setup(env, tmp_path):
    (tmp_path / "empty-bundle").mkdir()
    r = env.run("--bundle", str(tmp_path / "empty-bundle"))
    assert r.returncode == 2, _out(r)
    assert "bin/serialwrap" in _out(r)
    assert env.setup_args() is None


def test_bundle_and_version_are_exclusive(env, tmp_path):
    bundle = _make_bundle(tmp_path / "bundle")
    r = env.run("--bundle", str(bundle), "--version", VERSION)
    assert r.returncode == 2, _out(r)
    assert env.setup_args() is None


@pytest.mark.parametrize("bad", ["latest", "0.4", "v0.4.0.1", "0.4.0;rm"])
def test_invalid_version_rejected(env, bad):
    r = env.run("--version", bad)
    assert r.returncode == 2, _out(r)
    assert env.setup_args() is None


# ---------- 參數轉交與 rc 透傳 ----------

def test_args_after_double_dash_passed_verbatim(env, tmp_path):
    bundle = _make_bundle(tmp_path / "bundle")
    r = env.run("--bundle", str(bundle), "--", "--version", "--bundle", "a b", "--", "-h")
    assert r.returncode == 0, _out(r)
    assert env.setup_args() == ["setup", "--version", "--bundle", "a b", "--", "-h"]


@pytest.mark.parametrize("rc", [1, 3, 7])
def test_setup_rc_is_propagated(env, tmp_path, rc):
    bundle = _make_bundle(tmp_path / "bundle")
    (env.home / ".local" / "pipx" / "venvs" / "serialwrap").mkdir(parents=True)
    r = env.run("--bundle", str(bundle), FAKE_SETUP_RC=str(rc))
    assert r.returncode == rc, _out(r)
    assert env.setup_args() == ["setup"]
    # setup 失敗時不提示移除舊 pipx（入口未必已由 bundle 接管）
    assert "pipx uninstall serialwrap" not in _out(r)
    assert env.tmpdir_empty()


# ---------- 下載 ----------

def test_download_explicit_version(env, tmp_path):
    bundle = _make_bundle(tmp_path / "bundle")
    data = _tar_bytes(bundle, top=f"serialwrap-{VERSION}-linux-x86_64")
    with _ReleaseServer() as srv:
        srv.publish(VERSION, data, _sums_for("other-file.zip", b"x") + _sums_for(TARBALL, data))
        r = env.run("--version", VERSION, "--user", SERIALWRAP_RELEASE_BASE_URL=srv.base)
    assert r.returncode == 0, _out(r)
    assert env.setup_args() == ["setup", "--user"]
    assert f"/releases/download/v{VERSION}/{TARBALL}" in srv.requests
    assert f"/releases/download/v{VERSION}/SHA256SUMS" in srv.requests
    assert "/releases/latest" not in srv.requests
    assert env.tmpdir_empty()


@pytest.mark.parametrize("downloader", ["curl", "wget"])
def test_download_latest_resolves_redirect(env, tmp_path, downloader):
    if shutil.which(downloader) is None:
        pytest.skip(f"cap_missing:{downloader}：host 無 {downloader}（證據不足，非 PASS）")
    latest = CURRENT_VERSION
    bundle = _make_bundle(tmp_path / "bundle")
    data = _tar_bytes(bundle, top=None)
    with _ReleaseServer(latest=f"v{latest}") as srv:
        srv.publish(latest, data, _sums_for(f"serialwrap-{latest}-linux-x86_64.tar.gz", data))
        r = env.run(SERIALWRAP_RELEASE_BASE_URL=srv.base, SERIALWRAP_INSTALL_DOWNLOADER=downloader)
    assert r.returncode == 0, _out(r)
    assert env.setup_args() == ["setup"]
    assert "/releases/latest" in srv.requests
    assert f"/releases/download/v{latest}/serialwrap-{latest}-linux-x86_64.tar.gz" in srv.requests
    assert latest in _out(r)
    assert env.tmpdir_empty()


def test_sha256_mismatch_does_not_run_setup(env, tmp_path):
    bundle = _make_bundle(tmp_path / "bundle")
    data = _tar_bytes(bundle, top=None)
    with _ReleaseServer() as srv:
        srv.publish(VERSION, data, f"{'0' * 64}  {TARBALL}\n")
        r = env.run("--version", VERSION, SERIALWRAP_RELEASE_BASE_URL=srv.base)
    assert r.returncode != 0, _out(r)
    assert "SHA256" in _out(r)
    assert env.setup_args() is None
    assert env.tmpdir_empty()


def test_missing_sha256sums_row_fails(env, tmp_path):
    bundle = _make_bundle(tmp_path / "bundle")
    data = _tar_bytes(bundle, top=None)
    with _ReleaseServer() as srv:
        # 只有名稱相近的列（前綴／後綴不同）不算：必須逐欄位完全相符
        srv.publish(VERSION, data, _sums_for(TARBALL + ".sig", data) + _sums_for("x" + TARBALL, data))
        r = env.run("--version", VERSION, SERIALWRAP_RELEASE_BASE_URL=srv.base)
    assert r.returncode != 0, _out(r)
    assert "SHA256SUMS" in _out(r)
    assert env.setup_args() is None
    assert env.tmpdir_empty()


def test_missing_sha256sums_file_fails(env, tmp_path):
    bundle = _make_bundle(tmp_path / "bundle")
    data = _tar_bytes(bundle, top=None)
    with _ReleaseServer() as srv:
        srv.publish(VERSION, data, None)
        r = env.run("--version", VERSION, SERIALWRAP_RELEASE_BASE_URL=srv.base)
    assert r.returncode != 0, _out(r)
    assert env.setup_args() is None
    assert env.tmpdir_empty()


def test_missing_release_asset_fails(env):
    with _ReleaseServer() as srv:
        r = env.run("--version", "0.3.2", SERIALWRAP_RELEASE_BASE_URL=srv.base)
    assert r.returncode != 0, _out(r)
    assert env.setup_args() is None
    assert env.tmpdir_empty()


# ---------- 系統需求 ----------

@pytest.mark.parametrize("override,needle", [
    ({"SERIALWRAP_INSTALL_ARCH": "aarch64"}, "x86_64"),
    ({"SERIALWRAP_INSTALL_GLIBC": "2.35"}, "2.39"),
    ({"SERIALWRAP_INSTALL_GLIBC": "2.4"}, "2.39"),
    ({"SERIALWRAP_INSTALL_GLIBC": "unknown"}, "glibc"),
    ({"SERIALWRAP_INSTALL_PYTHON312": "/nonexistent/python3.12"}, "python3.12"),
])
def test_requirement_unmet_rc2_without_setup(env, tmp_path, override, needle):
    bundle = _make_bundle(tmp_path / "bundle")
    with _ReleaseServer() as srv:
        r_bundle = env.run("--bundle", str(bundle), **override)
        r_download = env.run("--version", VERSION, SERIALWRAP_RELEASE_BASE_URL=srv.base, **override)
    for r in (r_bundle, r_download):
        assert r.returncode == 2, _out(r)
        assert needle in r.stderr
        assert "requirement" in r.stderr.lower()
    assert env.setup_args() is None
    assert srv.requests == [], "需求不符時不得開始下載"
    assert env.tmpdir_empty()


# 退役包（不含 Python daemon）的 manifest：正式建包以 indent=2、sort_keys=True 寫出。
RETIRED_MANIFEST = json.dumps(
    {"components": {"daemon": {"state_schema": "python-state-v0"}}, "retirement": {"python_daemon": "removed"}, "stage": "3"},
    indent=2, sort_keys=True)
NO_PYTHON = {"SERIALWRAP_INSTALL_PYTHON312": "/nonexistent/python3.12"}
FUTURE = "1.0.0"  # 0.6 以後的版本要看實際的包才知道需不需要 python3.12


def _make_retired_bundle(root: Path, *, manifest: str = RETIRED_MANIFEST) -> Path:
    _make_bundle(root)
    (root / "versions" / VERSION / "release-manifest.json").write_text(manifest, encoding="utf-8")
    return root


@pytest.mark.parametrize("source", ["dir", "version_dir", "tarball", "version", "latest"])
def test_retired_bundle_installs_without_python312(env, tmp_path, source):
    """退役包不需要 python3.12：是否需要由實際取得的包決定，所有來源都一樣。"""
    bundle = _make_retired_bundle(tmp_path / "bundle")
    data = _tar_bytes(bundle, top=None)
    if source == "version_dir":
        bundle = bundle / "versions" / VERSION
        _write_exec(bundle / "bin" / "serialwrap", FAKE_SETUP)
    if source == "tarball":
        bundle = tmp_path / TARBALL
        bundle.write_bytes(data)
    with _ReleaseServer(latest=f"v{FUTURE}") as srv:
        srv.publish(FUTURE, data, _sums_for(f"serialwrap-{FUTURE}-linux-x86_64.tar.gz", data))
        args = {"version": ("--version", FUTURE), "latest": ()}.get(source, ("--bundle", str(bundle)))
        r = env.run(*args, SERIALWRAP_RELEASE_BASE_URL=srv.base, **NO_PYTHON)
    assert r.returncode == 0, _out(r)
    assert env.setup_args() == ["setup"]
    assert env.tmpdir_empty()


@pytest.mark.parametrize("defect", ["no_marker", "wrong_stage", "py_tree", "no_manifest", "two_versions"])
@pytest.mark.parametrize("source", ["dir", "version"])
def test_bundle_not_proven_retired_still_requires_python312(env, tmp_path, defect, source):
    """只有明確的退役包才免 python3.12；其餘一律在 setup 之前以 rc=2 停止，不留下暫存檔。"""
    manifest = {
        "no_marker": '{"stage": "rust-2"}',
        "wrong_stage": RETIRED_MANIFEST.replace('"3"', '"rust-2"'),
    }.get(defect, RETIRED_MANIFEST)
    bundle = _make_retired_bundle(tmp_path / "bundle", manifest=manifest)
    version_dir = bundle / "versions" / VERSION
    if defect == "py_tree":
        _write_exec(version_dir / "py" / "bin" / "python3", "#!/bin/sh\n")
    elif defect == "no_manifest":
        (version_dir / "release-manifest.json").unlink()
    elif defect == "two_versions":
        shutil.copytree(version_dir, bundle / "versions" / "0.5.4")
    data = _tar_bytes(bundle, top=None)
    with _ReleaseServer() as srv:
        srv.publish(FUTURE, data, _sums_for(f"serialwrap-{FUTURE}-linux-x86_64.tar.gz", data))
        args = ("--version", FUTURE) if source == "version" else ("--bundle", str(bundle))
        r = env.run(*args, SERIALWRAP_RELEASE_BASE_URL=srv.base, **NO_PYTHON)
    assert r.returncode == 2, _out(r)
    assert "python3.12" in r.stderr and "requirement" in r.stderr.lower()
    assert env.setup_args() is None
    assert env.tmpdir_empty()


@pytest.mark.parametrize("version", ["0.5.4", "0.5.99"])
def test_latest_resolving_to_05x_requires_python312_before_download(env, version):
    """0.5.x 以前的包一定內附 Python runtime：解析出版本後就能判斷，不下載任何資產。"""
    with _ReleaseServer(latest=f"v{version}") as srv:
        r = env.run(SERIALWRAP_RELEASE_BASE_URL=srv.base, **NO_PYTHON)
    assert r.returncode == 2, _out(r)
    assert "python3.12" in r.stderr
    assert not any("/download/" in path for path in srv.requests), srv.requests
    assert env.setup_args() is None
    assert env.tmpdir_empty()


def test_all_unmet_requirements_are_reported_together(env):
    r = env.run("--version", VERSION, SERIALWRAP_INSTALL_ARCH="aarch64", SERIALWRAP_INSTALL_GLIBC="2.35", **NO_PYTHON)
    assert r.returncode == 2, _out(r)
    for needle in ("x86_64", "2.39", "python3.12"):
        assert needle in r.stderr


def test_newer_glibc_accepted(env, tmp_path):
    bundle = _make_bundle(tmp_path / "bundle")
    for glibc in ("2.39", "2.40", "2.100", "3.0"):
        env.setup_log.unlink(missing_ok=True)
        r = env.run("--bundle", str(bundle), SERIALWRAP_INSTALL_GLIBC=glibc)
        assert r.returncode == 0, glibc + _out(r)
        assert env.setup_args() == ["setup"]


# ---------- 舊 pipx 安裝提示 ----------

def test_pipx_list_hint_without_auto_uninstall(env, tmp_path):
    bundle = _make_bundle(tmp_path / "bundle")
    r = env.run("--bundle", str(bundle), FAKE_PIPX_LIST="serialwrap 0.3.2\nother 1.0\n")
    assert r.returncode == 0, _out(r)
    assert "pipx uninstall serialwrap" in _out(r)
    calls = env.pipx_log.read_text(encoding="utf-8").splitlines()
    assert calls and all(c.startswith("list") for c in calls), calls


def test_pipx_venv_dir_hint(env, tmp_path):
    bundle = _make_bundle(tmp_path / "bundle")
    venv = env.home / ".local" / "pipx" / "venvs" / "serialwrap"
    venv.mkdir(parents=True)
    r = env.run("--bundle", str(bundle))
    assert r.returncode == 0, _out(r)
    assert "pipx uninstall serialwrap" in _out(r)
    assert venv.is_dir()
    calls = env.pipx_log.read_text(encoding="utf-8").splitlines() if env.pipx_log.exists() else []
    assert not any("uninstall" in c for c in calls), calls


def test_no_pipx_hint_without_legacy_install(env, tmp_path):
    bundle = _make_bundle(tmp_path / "bundle")
    r = env.run("--bundle", str(bundle), FAKE_PIPX_LIST="serialwrap-other 1.0\n")
    assert r.returncode == 0, _out(r)
    assert "pipx uninstall" not in _out(r)


# ---------- 退役包（1.0.0 起）安裝成功後移除舊 pipx 安裝 ----------
#
# 規則表（只在本次安裝的是退役包、且 setup rc=0 時進入；清理結果不改變安裝結果）：
#
# | 情況                                              | 舊 venv | 說明                                   |
# |---------------------------------------------------|---------|----------------------------------------|
# | 入口已指向新包、venv 沒人用、確認是 serialwrap     | 移除    | 有無 pipx 都直接刪目錄，不呼叫 uninstall |
# | 裝 0.5.x（非退役包）或開發用候選包                 | 保留    | 維持只提示／不處理                     |
# | setup 失敗                                         | 保留    | rc 原樣透傳                            |
# | 任一入口不是新包、`--version` 不符                 | 保留    | 說明原因                               |
# | 有行程使用該 venv（含以相對路徑啟動）              | 保留    | 說明原因                               |
# | venv 是 symlink、實際路徑不是 venvs/serialwrap     | 保留    | 說明原因                               |
# | 缺 pipx_metadata.json、主套件不符或沒有 sw_core    | 保留    | 無法確認是 serialwrap                  |
# | 目錄無法改名                                       | 保留    | 不刪                                   |
# | 沒有舊安裝                                         | —       | 不輸出                                 |

INSTALLING_SETUP = """#!/usr/bin/env bash
# 假退役包的 CLI：setup 會安裝到 HOME 並把入口指向新版本；FAKE_ENTRIES 決定實際接管哪些入口。
if [[ "${1:-}" == --version ]]; then
  echo "serialwrap ${FAKE_VERSION:-1.0.0} (code 0123456789ab)"
  exit 0
fi
printf '%s\\n' "$@" > "$FAKE_SETUP_LOG"
[[ "${FAKE_SETUP_RC:-0}" == 0 ]] || exit "$FAKE_SETUP_RC"
data="$HOME/.local/share/serialwrap/versions"
mkdir -p "$data" "$HOME/.local/bin"
cp -R "$FAKE_BUNDLE/versions/1.0.0" "$data/1.0.0"
for name in ${FAKE_ENTRIES-serialwrap serialwrapd}; do
  ln -sfn "$data/1.0.0/bin/$name" "$HOME/.local/bin/$name"
done
"""

RECORDING_PIPX = """#!/usr/bin/env bash
# 假 pipx：只記錄呼叫；清理不得呼叫 uninstall（真的 pipx 會連新版入口一起刪）。
printf '%s\\n' "$*" >> "$FAKE_PIPX_LOG"
"""


class _Legacy:
    """已有舊 pipx 安裝的 HOME：舊 venv、別的 pipx 套件、設定、狀態與前一個 bundle 版本。"""

    def __init__(self, env: _Env, pipx_home: str = ".local/share/pipx", *, pipx: bool = True) -> None:
        self.env = env
        self.bundle = env.tmp / "retired-bundle"
        version_dir = self.bundle / "versions" / FUTURE
        for path in (self.bundle / "bin" / "serialwrap", version_dir / "bin" / "serialwrap", version_dir / "bin" / "serialwrapd"):
            _write_exec(path, INSTALLING_SETUP)
        (version_dir / "release-manifest.json").write_text(RETIRED_MANIFEST, encoding="utf-8")
        self.venv = env.home / pipx_home / "venvs" / "serialwrap"
        _write_exec(self.venv / "bin" / "serialwrapd", "#!/bin/sh\n")
        (self.venv / "lib" / "python3.12" / "site-packages" / "sw_core").mkdir(parents=True)
        (self.venv / "pipx_metadata.json").write_text(
            json.dumps(
                {"injected_packages": {"x": {"package": "x"}}, "main_package": {"apps": ["serialwrap"], "package": "serialwrap"}},
                indent=4), encoding="utf-8")
        self.bin = env.home / ".local" / "bin"
        self.bin.mkdir(parents=True)
        for name in ("serialwrap", "serialwrapd"):
            (self.bin / name).symlink_to(self.venv / "bin" / name)
        self.keep = [
            self.venv.parent / "serialwrap-other" / "keep", self.venv.parent / "other" / "keep",
            env.home / ".config" / "serialwrap" / "config.yaml",
            env.home / ".config" / "serialwrap" / "profiles" / "a.yaml",
            env.home / ".local" / "state" / "serialwrap" / "state.json",
            env.home / ".local" / "state" / "serialwrap" / "wal" / "raw.wal.ndjson",
            env.home / ".local" / "share" / "serialwrap" / "versions" / "0.5.4" / "keep",
        ]
        for path in self.keep:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(path.name, encoding="utf-8")
        self.extra = {"FAKE_BUNDLE": str(self.bundle), **NO_PYTHON}
        if pipx:
            _write_exec(env.stub_bin / "pipx", RECORDING_PIPX)
        else:
            # host 可能裝了 pipx：/usr/bin 的其他指令照常可用，只拿掉它。
            nopipx = env.tmp / "bin-without-pipx"
            nopipx.mkdir()
            for name in os.listdir("/usr/bin"):
                if name != "pipx":
                    (nopipx / name).symlink_to(Path("/usr/bin") / name)
            self.extra["PATH"] = str(nopipx)

    def run(self, **extra: str) -> subprocess.CompletedProcess[str]:
        return self.env.run("--bundle", str(self.bundle), **{**self.extra, **extra})

    def uninstalls(self) -> list[str]:
        log = self.env.pipx_log
        return [c for c in log.read_text(encoding="utf-8").splitlines() if "uninstall" in c] if log.exists() else []

    def assert_unrelated_kept(self) -> None:
        assert [p for p in self.keep if not p.is_file() or p.read_text(encoding="utf-8") != p.name] == []

    def assert_entries_new(self) -> None:
        versions = self.env.home / ".local" / "share" / "serialwrap" / "versions"
        for name in ("serialwrap", "serialwrapd"):
            assert (self.bin / name).resolve() == versions / FUTURE / "bin" / name

    def assert_kept(self, r: subprocess.CompletedProcess[str], reason: str) -> None:
        assert r.returncode == 0, _out(r)
        assert self.venv.exists() and (self.venv / "bin" / "serialwrapd").is_file()
        assert "保留舊版 pipx 安裝" in _out(r) and reason in _out(r), _out(r)
        self.assert_unrelated_kept()


@pytest.mark.parametrize("pipx", [True, False], ids=["pipx", "no_pipx"])
@pytest.mark.parametrize("location", ["share", "local", "custom"])
def test_retired_install_removes_legacy_pipx_venv(env, location, pipx):
    home = {"share": ".local/share/pipx", "local": ".local/pipx", "custom": "my [ab] pipx"}[location]
    legacy = _Legacy(env, home, pipx=pipx)
    r = legacy.run(**({"PIPX_HOME": str(env.home / home)} if location == "custom" else {}))
    assert r.returncode == 0, _out(r)
    assert not legacy.venv.exists()
    assert legacy.uninstalls() == []
    assert not list(legacy.venv.parent.glob(".serialwrap-removing*"))
    assert "已移除舊版 pipx 安裝" in _out(r)
    legacy.assert_unrelated_kept()
    legacy.assert_entries_new()


def test_retired_install_removes_every_known_legacy_location(env):
    """兩個預設位置都有舊安裝時都要移除。"""
    legacy = _Legacy(env)
    second = env.home / ".local" / "pipx" / "venvs" / "serialwrap"
    shutil.copytree(legacy.venv, second)
    r = legacy.run()
    assert r.returncode == 0, _out(r)
    assert not legacy.venv.exists() and not second.exists()
    legacy.assert_unrelated_kept()


def test_retired_install_same_location_through_symlink_is_removed_once(env):
    legacy = _Legacy(env)
    (env.home / ".local" / "pipx").symlink_to(env.home / ".local" / "share" / "pipx")
    r = legacy.run()
    assert r.returncode == 0, _out(r)
    assert not legacy.venv.exists() and _out(r).count("已移除舊版 pipx 安裝") == 1


@pytest.mark.parametrize("pipx", [True, False], ids=["pipx", "no_pipx"])
def test_failed_setup_never_removes_legacy_install(env, pipx):
    legacy = _Legacy(env, pipx=pipx)
    r = legacy.run(FAKE_SETUP_RC="7")
    assert r.returncode == 7, _out(r)
    assert (legacy.venv / "bin" / "serialwrapd").is_file() and legacy.uninstalls() == []
    legacy.assert_unrelated_kept()


@pytest.mark.parametrize("pipx", [True, False], ids=["pipx", "no_pipx"])
@pytest.mark.parametrize("extra", [
    {"FAKE_ENTRIES": ""}, {"FAKE_ENTRIES": "serialwrap"}, {"FAKE_ENTRIES": "serialwrapd"}, {"FAKE_VERSION": "0.5.4"},
], ids=["none", "cli_only", "daemon_only", "version_mismatch"])
def test_legacy_install_kept_when_entries_are_not_the_new_bundle(env, extra, pipx):
    legacy = _Legacy(env, pipx=pipx)
    legacy.assert_kept(legacy.run(**extra), "入口")
    assert legacy.uninstalls() == []


def test_legacy_install_kept_when_entry_is_another_bundle_version(env):
    """`-- --rollback` 之類的 setup 也會回 0，但入口不是本次的包。"""
    legacy = _Legacy(env)
    (legacy.bundle / "bin" / "serialwrap").write_text(
        INSTALLING_SETUP + 'echo "{}" > "$data/1.0.0/release-manifest.json"\n', encoding="utf-8")
    legacy.assert_kept(legacy.run(), "入口")
    assert legacy.uninstalls() == []


@pytest.mark.parametrize("pipx", [True, False], ids=["pipx", "no_pipx"])
@pytest.mark.parametrize("use", ["argv", "cwd", "relative_argv", "relative_argv_chdir", "relative_from_venv_chdir", "open_file"])
def test_legacy_install_kept_while_a_process_uses_it(env, use, pipx):
    legacy = _Legacy(env, pipx=pipx)
    python = legacy.venv / "bin" / "python"
    python.symlink_to("/usr/bin/sleep")  # venv 的 python 也是指向系統直譯器的 symlink：exe 看不出 venv
    argv = {"argv": [str(python), "60"], "relative_argv": ["venvs/serialwrap/bin/python", "60"],
            "relative_argv_chdir": ["venvs/serialwrap/bin/python"], "relative_from_venv_chdir": ["bin/python"]}.get(use, ["/usr/bin/sleep", "60"])
    cwd = {"cwd": legacy.venv, "relative_argv": legacy.venv.parent.parent, "relative_argv_chdir": legacy.venv.parent.parent,
           "relative_from_venv_chdir": legacy.venv}.get(use, env.tmp)
    with (legacy.venv / "pipx_metadata.json").open(encoding="utf-8") as held:
        if use.endswith("_chdir"):  # 啟動後自己換到別的目錄，命令列仍是原本的相對路徑
            python.unlink()
            python.symlink_to("/usr/bin/python3")
            argv = [argv[0], "-S", "-c", "import os, time; os.chdir('/'); time.sleep(60)"]
        proc = subprocess.Popen(
            argv, cwd=str(cwd), env={**os.environ, "PWD": str(cwd)}, stdin=held if use == "open_file" else subprocess.DEVNULL)
    try:
        if use.endswith("_chdir"):
            deadline = time.monotonic() + 10
            while os.readlink(f"/proc/{proc.pid}/cwd") != "/":
                assert time.monotonic() < deadline
                time.sleep(0.01)
        r = legacy.run()
    finally:
        proc.kill()
        proc.wait()
    legacy.assert_kept(r, "使用中")
    assert re.search(rf"\b{proc.pid}\b", _out(r)), _out(r)
    assert legacy.uninstalls() == []


@pytest.mark.parametrize("pipx", [True, False], ids=["pipx", "no_pipx"])
@pytest.mark.parametrize("level", ["venv", "venvs"])
def test_symlinked_legacy_venv_is_never_removed(env, level, pipx):
    legacy = _Legacy(env, pipx=pipx)
    link = legacy.venv if level == "venv" else legacy.venv.parent
    real = env.home / "elsewhere"
    link.rename(real)
    link.symlink_to(real)
    legacy.assert_kept(legacy.run(), "實體目錄")
    assert link.is_symlink() and legacy.uninstalls() == []


@pytest.mark.parametrize("pipx", [True, False], ids=["pipx", "no_pipx"])
@pytest.mark.parametrize("defect", ["no_sw_core", "no_metadata", "other_package", "injected"])
def test_unidentified_venv_is_never_deleted(env, defect, pipx):
    """同名目錄不代表是 serialwrap；有沒有 pipx 都要先確認身分。"""
    legacy = _Legacy(env, pipx=pipx)
    metadata = legacy.venv / "pipx_metadata.json"
    if defect == "no_sw_core":
        (legacy.venv / "lib" / "python3.12" / "site-packages" / "sw_core").rmdir()
    elif defect == "no_metadata":
        metadata.unlink()
    else:
        # injected：主套件是別的，serialwrap 只是用 pipx inject 加進去的。
        injected = {"serialwrap": {"package": "serialwrap"}} if defect == "injected" else {}
        metadata.write_text(
            json.dumps({"injected_packages": injected, "main_package": {"package": "other"}}), encoding="utf-8")
    legacy.assert_kept(legacy.run(), "無法確認")
    assert legacy.uninstalls() == []


def test_pipx_home_is_not_expanded_as_a_pattern(env):
    """PIPX_HOME 含 [] 時不得比對到鄰近目錄的 sw_core。"""
    legacy = _Legacy(env, "pipx-[ab]")
    shutil.copytree(legacy.venv, env.home / "pipx-a" / "venvs" / "serialwrap")
    (legacy.venv / "lib" / "python3.12" / "site-packages" / "sw_core").rmdir()
    legacy.assert_kept(legacy.run(PIPX_HOME=str(env.home / "pipx-[ab]")), "無法確認")


def test_dev_candidate_never_removes_legacy_install(env):
    legacy = _Legacy(env)
    manifest = json.dumps({**json.loads(RETIRED_MANIFEST), "dev_build": True}, indent=2)
    (legacy.bundle / "versions" / FUTURE / "release-manifest.json").write_text(manifest, encoding="utf-8")
    python = env.tmp / "python3.12"
    _write_exec(python, "#!/bin/sh\n")
    r = legacy.run(SERIALWRAP_INSTALL_PYTHON312=str(python))
    assert r.returncode == 0, _out(r)
    assert (legacy.venv / "bin" / "serialwrapd").is_file() and "已移除" not in _out(r)


@pytest.mark.skipif(os.geteuid() == 0, reason="root 不受目錄權限限制")
def test_legacy_install_kept_when_it_cannot_be_renamed(env):
    legacy = _Legacy(env)
    legacy.venv.parent.chmod(0o500)
    try:
        r = legacy.run()
    finally:
        legacy.venv.parent.chmod(0o700)
    legacy.assert_kept(r, "無法改名")


def test_process_of_another_pipx_home_does_not_block_removal(env):
    legacy = _Legacy(env)
    other = env.home / "other-pipx"
    python = other / "venvs" / "serialwrap" / "bin" / "python"
    python.parent.mkdir(parents=True)
    python.symlink_to("/usr/bin/sleep")
    proc = subprocess.Popen(["venvs/serialwrap/bin/python", "60"], cwd=str(other), env={**os.environ, "PWD": str(other)})
    try:
        r = legacy.run()
    finally:
        proc.kill()
        proc.wait()
    assert r.returncode == 0 and not legacy.venv.exists(), _out(r)


def test_leftover_of_an_interrupted_removal_is_cleaned_next_time(env):
    legacy = _Legacy(env)
    leftover = legacy.venv.parent / ".serialwrap-removing.123"
    legacy.venv.rename(leftover)
    r = legacy.run()
    assert r.returncode == 0 and not leftover.exists(), _out(r)
    legacy.assert_unrelated_kept()


def test_leftover_cleanup_only_touches_names_it_created(env):
    """只清自己命名、而且確認是 pipx serialwrap 的目錄；改過名或同名但內容不符（456）的都不得刪。"""
    legacy = _Legacy(env)
    venvs = legacy.venv.parent
    leftover = venvs / ".serialwrap-removing.123"
    legacy.venv.rename(leftover)
    kept = [venvs / f".serialwrap-removing.{suffix}" for suffix in ("123.bak", "123 old", "12a", "bak", "456")]
    for path in kept:
        path.mkdir()
        (path / "data").write_text("使用者備份", encoding="utf-8")
    r = legacy.run()
    assert r.returncode == 0 and not leftover.exists(), _out(r)
    assert all((path / "data").is_file() for path in kept), _out(r)
    assert str(kept[-1]) in _out(r)


def test_interrupted_removal_puts_the_legacy_venv_back(env):
    """改名後、刪除前被中止：舊安裝回到原位，重跑可以正常清掉。"""
    legacy = _Legacy(env)
    stub = env.stub_bin / "mv"
    _write_exec(stub, '#!/bin/sh\n/usr/bin/mv "$@" || exit 1\n'
                      'case "$4" in *.serialwrap-removing.*) kill -TERM "$PPID" ;; esac\n')
    r = legacy.run()
    assert r.returncode == 143, _out(r)
    assert (legacy.venv / "bin" / "serialwrapd").is_file()
    assert not list(legacy.venv.parent.glob(".serialwrap-removing*"))
    stub.unlink()
    assert legacy.run().returncode == 0 and not legacy.venv.exists()


@pytest.mark.skipif(os.geteuid() == 0, reason="root 不受目錄權限限制")
def test_unremovable_custom_shim_does_not_fail_the_install(env):
    legacy = _Legacy(env)
    shims = env.home / "shims"
    shims.mkdir()
    (shims / "serialwrap").symlink_to(legacy.venv / "bin" / "serialwrap")
    shims.chmod(0o500)
    try:
        r = legacy.run(PIPX_BIN_DIR=str(shims))
    finally:
        shims.chmod(0o700)
    assert r.returncode == 0, _out(r)
    assert not legacy.venv.exists() and str(shims / "serialwrap") in _out(r)


def test_custom_pipx_bin_dir_drops_only_links_into_the_removed_venv(env):
    legacy = _Legacy(env)
    shims = env.home / "shims"
    shims.mkdir()
    other = env.home / "other-serialwrapd"
    other.write_text("keep", encoding="utf-8")
    (shims / "serialwrap").symlink_to(legacy.venv / "bin" / "serialwrap")
    (shims / "serialwrapd").symlink_to(other)
    r = legacy.run(PIPX_BIN_DIR=str(shims))
    assert r.returncode == 0, _out(r)
    assert not (shims / "serialwrap").is_symlink() and (shims / "serialwrapd").resolve() == other
    legacy.assert_entries_new()


def test_retired_install_without_legacy_install_is_silent(env):
    legacy = _Legacy(env)
    shutil.rmtree(legacy.venv)
    r = legacy.run()
    assert r.returncode == 0, _out(r)
    assert legacy.uninstalls() == [] and "pipx" not in _out(r)
    legacy.assert_unrelated_kept()


def test_05x_install_still_only_hints(env, tmp_path):
    legacy = _Legacy(env)
    r = env.run("--bundle", str(_make_bundle(tmp_path / "bundle")))
    assert r.returncode == 0, _out(r)
    assert "pipx uninstall serialwrap" in _out(r)
    assert (legacy.venv / "bin" / "serialwrapd").is_file() and legacy.uninstalls() == []


# ---------- v053 E3 P4：Linux 同時發布 .tar.xz 與 .tar.gz ----------

XZ_TARBALL = f"serialwrap-{VERSION}-linux-x86_64.tar.xz"
TOP = f"serialwrap-{VERSION}-linux-x86_64"
# 與 xz-utils 同一個套件的指令；「沒有 xz」的主機上全部不存在。
XZ_TOOLS = frozenset({"xz", "unxz", "xzcat", "xzdec", "lzma", "unlzma", "lzcat", "lzmadec", "lzmainfo"})


def _raw_tar(bundle: Path, *, top: str | None) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tar:
        for path in sorted(bundle.rglob("*")):
            rel = path.relative_to(bundle).as_posix()
            tar.add(path, arcname=f"{top}/{rel}" if top else rel, recursive=False)
    return buf.getvalue()


def _both_formats(bundle: Path) -> tuple[bytes, bytes]:
    """同一個 tar 串流各壓一份 gzip 與 xz：內容逐檔相同。"""
    raw = _raw_tar(bundle, top=TOP)
    return gzip.compress(raw, mtime=0), lzma.compress(raw)


def _require_xz() -> None:
    if shutil.which("xz") is None:
        pytest.skip("cap_missing:xz：host 無 xz（證據不足，非 PASS）")


def _path_without_xz(env: _Env) -> str:
    """模擬沒有 xz-utils 的主機：/usr/bin 的其他指令照常可用，只拿掉 xz 家族。"""
    nox = env.tmp / "bin-without-xz"
    nox.mkdir(exist_ok=True)
    for name in os.listdir("/usr/bin"):
        if name not in XZ_TOOLS and not (nox / name).exists():
            (nox / name).symlink_to(Path("/usr/bin") / name)
    path = f"{env.stub_bin}:{nox}"
    probe = subprocess.run(["bash", "-c", "command -v xz || echo none"], env={"PATH": path},
                           capture_output=True, text=True, check=False)
    assert probe.stdout.strip() == "none", f"測試環境仍找得到 xz：{probe.stdout}"
    return path


def _publish_dual(srv: _ReleaseServer, gz: bytes, xz: bytes, *, xz_sum: str | None = None) -> None:
    sums = _sums_for(TARBALL, gz) + (f"{xz_sum}  {XZ_TARBALL}\n" if xz_sum else _sums_for(XZ_TARBALL, xz))
    srv.publish(VERSION, gz, sums)
    srv.publish_file(VERSION, XZ_TARBALL, xz)


def test_v053_download_prefers_xz_when_host_has_xz(env, tmp_path):
    """P4：release 同時有 xz 與 gzip、主機有 xz 時取 xz，並以 SHA256SUMS 核對。"""
    _require_xz()
    gz, xz = _both_formats(_make_bundle(tmp_path / "bundle"))
    with _ReleaseServer() as srv:
        _publish_dual(srv, gz, xz)
        r = env.run("--version", VERSION, "--", "--on-demand", SERIALWRAP_RELEASE_BASE_URL=srv.base)
    assert r.returncode == 0, _out(r)
    assert env.setup_args() == ["setup", "--on-demand"]
    assert srv.asked(XZ_TARBALL) and srv.asked("SHA256SUMS")
    assert not srv.asked(TARBALL), "主機有 xz 時不得再下載 gzip"
    assert f"SHA256 驗證通過（checksum OK）：{XZ_TARBALL}" in r.stdout
    assert env.tmpdir_empty()


def test_v053_download_without_xz_takes_gzip(env, tmp_path):
    """P4：主機沒有 xz 時取 gzip，同樣核對 SHA256SUMS。"""
    gz, xz = _both_formats(_make_bundle(tmp_path / "bundle"))
    with _ReleaseServer() as srv:
        _publish_dual(srv, gz, xz)
        r = env.run("--version", VERSION, SERIALWRAP_RELEASE_BASE_URL=srv.base, PATH=_path_without_xz(env))
    assert r.returncode == 0, _out(r)
    assert env.setup_args() == ["setup"]
    assert srv.asked(TARBALL) and not srv.asked(XZ_TARBALL)
    assert f"SHA256 驗證通過（checksum OK）：{TARBALL}" in r.stdout
    assert env.tmpdir_empty()


def test_v053_xz_checksum_mismatch_stops_without_gzip_fallback(env, tmp_path):
    """P4：xz 檔雜湊錯即停止，不改抓 gzip、不執行 setup、不留暫存。"""
    _require_xz()
    gz, xz = _both_formats(_make_bundle(tmp_path / "bundle"))
    with _ReleaseServer() as srv:
        _publish_dual(srv, gz, xz, xz_sum="0" * 64)
        r = env.run("--version", VERSION, SERIALWRAP_RELEASE_BASE_URL=srv.base)
    assert r.returncode == 1, _out(r)
    assert "SHA256" in r.stderr and XZ_TARBALL in r.stderr
    assert env.setup_args() is None
    assert not srv.asked(TARBALL), "xz 驗證失敗不得退回 gzip"
    assert env.tmpdir_empty()


def test_v053_corrupt_xz_with_matching_sum_fails_without_setup(env, tmp_path):
    """P4：雜湊相符但解壓失敗（例如發布端壞檔）同樣停止，不留半套。"""
    _require_xz()
    gz, _ = _both_formats(_make_bundle(tmp_path / "bundle"))
    broken = b"\xfd7zXZ\x00" + b"not-an-xz-stream" * 8
    with _ReleaseServer() as srv:
        _publish_dual(srv, gz, broken)
        r = env.run("--version", VERSION, SERIALWRAP_RELEASE_BASE_URL=srv.base)
    assert r.returncode == 1, _out(r)
    assert "extract" in r.stderr
    assert env.setup_args() is None
    assert env.tmpdir_empty()


def test_v053_gzip_only_old_release_still_installs(env, tmp_path):
    """P4：0.5.2 以前只有 gzip 的 release（SHA256SUMS 沒有 xz 列）照舊取 gzip，即使主機有 xz。"""
    bundle = _make_bundle(tmp_path / "bundle")
    data = _tar_bytes(bundle, top=TOP)
    with _ReleaseServer() as srv:
        srv.publish(VERSION, data, _sums_for(TARBALL, data))
        r = env.run("--version", VERSION, SERIALWRAP_RELEASE_BASE_URL=srv.base)
    assert r.returncode == 0, _out(r)
    assert env.setup_args() == ["setup"]
    assert srv.asked(TARBALL) and not srv.asked(XZ_TARBALL)
    assert env.tmpdir_empty()


def test_v053_old_install_sh_takes_gzip_from_new_release(env, tmp_path):
    """P4：0.5.2 的 install.sh 對同時有 xz 與 gzip 的新 release 照舊取 gzip 並安裝成功。"""
    old = subprocess.run(["git", "-C", str(REPO), "show", "v0.5.2:install.sh"],
                         capture_output=True, check=False)
    assert old.returncode == 0, f"需要 v0.5.2 tag（CI checkout 為 fetch-depth: 0）：{old.stderr!r}"
    script = tmp_path / "install-0.5.2.sh"
    script.write_bytes(old.stdout)
    gz, xz = _both_formats(_make_bundle(tmp_path / "bundle"))
    with _ReleaseServer() as srv:
        _publish_dual(srv, gz, xz)
        r = env.run_script(script, "--version", VERSION, SERIALWRAP_RELEASE_BASE_URL=srv.base)
    assert r.returncode == 0, _out(r)
    assert env.setup_args() == ["setup"]
    assert srv.asked(TARBALL) and not srv.asked(XZ_TARBALL)
    assert env.tmpdir_empty()


def test_v053_offline_bundle_tar_xz(env, tmp_path):
    """P4：--bundle 也接受 .tar.xz。"""
    _require_xz()
    _, xz = _both_formats(_make_bundle(tmp_path / "bundle"))
    archive = tmp_path / XZ_TARBALL
    archive.write_bytes(xz)
    r = env.run("--bundle", str(archive), "--", "--on-demand")
    assert r.returncode == 0, _out(r)
    assert env.setup_args() == ["setup", "--on-demand"]
    assert env.tmpdir_empty()


def test_v053_offline_tar_xz_without_xz_fails_clearly(env, tmp_path):
    """P4：沒有 xz 的主機拿到 .tar.xz 時，明確指出缺 xz 並改用 .tar.gz，不執行 setup。"""
    _, xz = _both_formats(_make_bundle(tmp_path / "bundle"))
    archive = tmp_path / XZ_TARBALL
    archive.write_bytes(xz)
    r = env.run("--bundle", str(archive), PATH=_path_without_xz(env))
    assert r.returncode == 2, _out(r)
    assert "xz" in r.stderr and ".tar.gz" in r.stderr
    assert env.setup_args() is None
    assert env.tmpdir_empty()
