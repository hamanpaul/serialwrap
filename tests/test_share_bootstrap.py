"""免安裝分享的一行 PowerShell（issue 414 W6，Z16）：產生器、下載核對、執行與清理。

- 靜態與產生器：純 Python。
- 假環境（Linux 的 pwsh）：真的執行產生的一行命令與腳本，mirror 是本機 HTTP，發行檔裡的執行檔是記錄參數的假程式，
  只有「平台」區段換成 POSIX 版；下載、核對、持有、執行、清理都是正式腳本的同一段程式。
- 原生 Windows：`scripts/stage0/win-pytest.sh -m windows_native tests/test_share_bootstrap.py`，以系統內建的
  PowerShell 5.1（有 pwsh 時再加一輪）執行未替換平台區段的腳本；不開任何 COM，也不連公網。
"""
from __future__ import annotations

import contextlib
import hashlib
import http.server
import io
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import zipfile
from pathlib import Path
from typing import Any, Iterator

import pytest

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts" / "rust"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
from release_manifest_fakes import windows_manifest  # noqa: E402

VERSION = "9.8.7"
TAG = f"v{VERSION}-rc.2"
ZIP_NAME = f"serialwrap-{VERSION}-windows-x86_64.zip"
PROGRAMS = ("serialwrap.exe", "serialwrapd.exe", "serialwrap-share.exe")
PINNED = json.loads((ROOT / "tools" / "share" / "provider.json").read_text(encoding="utf-8"))
# 路徑同時含空白與非 ASCII。
ODD_NAME = "暫存 目錄 é"

# 假的 serialwrap.exe：記錄參數與工作目錄，依環境變數模擬留下／處置分享記錄、結束碼與占用。
FAKE_POSIX = r'''#!/usr/bin/env python3
import fcntl, json, os, pathlib, signal, sys, time
here = pathlib.Path(__file__).resolve().parent
root = here.parent
held = []
for name in ("serialwrap.exe", "serialwrapd.exe", "serialwrap-share.exe", "cloudflared.exe"):
    with open(here / name, "rb") as f:
        try:
            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            held.append(name)
with open(os.environ["SW_FAKE_RECORD"], "a", encoding="utf-8") as f:
    f.write(json.dumps({"argv": sys.argv[1:], "dir": str(here), "held": held, "cwd": os.getcwd()}) + "\n")
journal = root / "journal.json"
mode = os.environ.get("SW_FAKE_MODE", "")
if sys.argv[1:3] == ["share", "stop"]:
    pathlib.Path(os.environ.get("SW_FAKE_SETTLES", journal)).unlink(missing_ok=True)
elif mode == "pending":
    journal.write_text("{}")
elif mode == "running":
    journal.write_text("{}")
    print("ready", flush=True)
    while journal.exists():
        time.sleep(0.05)
elif mode == "interrupt":
    def stop(*_):
        time.sleep(1.0)
        with open(os.environ["SW_FAKE_RECORD"], "a", encoding="utf-8") as f:
            f.write(json.dumps({"stopped": sorted(p.name for p in here.iterdir())}) + "\n")
        sys.exit(0)
    signal.signal(signal.SIGINT, stop)
    journal.write_text("{}")
    journal.unlink()
    print("ready", flush=True)
    time.sleep(60)
sys.exit(int(os.environ.get("SW_FAKE_EXIT", "0")))
'''

# 正式腳本「平台」區段的 POSIX 版，只供測試；其餘程式不變。
PLATFORM_POSIX = r'''
function Assert-Platform { }
function Get-WorkRoot { return [IO.Path]::Combine([IO.Path]::GetTempPath(), 'serialwrap-share-test') }
function Get-OldRoot { return [IO.Path]::Combine([IO.Path]::GetTempPath(), 'old', 'serialwrap-share-test') }
function Assert-PrivateDirectory([string]$Path) {
    $item = New-Object IO.DirectoryInfo $Path
    if (-not $item.Exists -or $null -ne $item.LinkTarget) { throw "$Path 不是目前使用者專屬的真實目錄" }
}
function New-PrivateDirectory([string]$Path) { [void][IO.Directory]::CreateDirectory($Path, [IO.UnixFileMode]448) }
function New-ProgramFile([string]$Path) {
    $file = [IO.File]::Open($Path, 'CreateNew', 'Write', 'None')
    [IO.File]::SetUnixFileMode($Path, [IO.UnixFileMode]448)
    return $file
}
'''


def _module():
    import share_bootstrap

    return share_bootstrap


def _region() -> str:
    """正式腳本的「平台」區段。"""
    text = _module().TEMPLATE.read_text(encoding="utf-8-sig").replace("\r\n", "\n")
    return text.split("#region 平台\n", 1)[1].split("#endregion", 1)[0]


def _function(name: str) -> str:
    """平台區段裡的一個函式；到下一個頂層定義、註解或區段結尾為止。"""
    found = re.search(rf"(?ms)^function {name}\b.*?(?=^function |^#|\Z)", _region())
    assert found, name
    return found.group(0)


def _sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _program(program: bytes, name: str) -> bytes:
    return program + f"\n# {name}\n".encode()


def _manifest(program: bytes, provider: bytes) -> dict[str, Any]:
    """正式建包程式對這三支執行檔寫出的 manifest；釘住的隧道程式換成假檔案，其餘欄位照舊。"""
    with tempfile.TemporaryDirectory() as temp:
        version_dir, source = Path(temp) / "bundle", Path(temp) / "source"
        (version_dir / "bin").mkdir(parents=True)
        (source / "tools" / "share").mkdir(parents=True)
        for name in PROGRAMS:
            (version_dir / "bin" / name).write_bytes(_program(program, name))
        pinned = json.dumps({**PINNED, "sha256": _sha(provider)})
        (source / "tools" / "share" / "provider.json").write_text(pinned, encoding="utf-8")
        return windows_manifest(version_dir, version=VERSION, revision="a" * 40, source=source)


def _bundle(program: bytes, provider: bytes, *, manifest: dict[str, Any] | None = None) -> bytes:
    """最小的 Windows 安裝包：分享需要的三支執行檔與正式產生的 manifest。"""
    top = f"serialwrap-{VERSION}-windows-x86_64/versions/{VERSION}"
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as zipped:
        zipped.writestr(f"{top}/release-manifest.json", json.dumps(manifest or _manifest(program, provider)))
        for name in PROGRAMS:
            zipped.writestr(f"{top}/bin/{name}", _program(program, name))
    return out.getvalue()


class Mirror:
    """本機假 release mirror；可替換內容、宣告較長的長度後中斷連線。"""

    def __init__(self) -> None:
        self.files: dict[str, bytes] = {}
        self.cut: set[str] = set()
        self.hits: list[str] = []
        mirror = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802
                name = self.path.rsplit("/", 1)[-1]
                mirror.hits.append(name)
                data = mirror.files.get(name)
                if data is None:
                    self.send_error(404)
                    return
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data[: len(data) // 2] if name in mirror.cut else data)

            def log_message(self, *_: object) -> None:
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True)
        self.thread.start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)


class Scene:
    """一位使用者的環境：暫存目錄、目前目錄、mirror 與一行命令。"""

    def __init__(self, tmp_path: Path, mirror: Mirror, program: bytes, shell: str, *, platform: str | None, patience: int = 20) -> None:
        self.mirror, self.shell = mirror, shell
        base = tmp_path / ODD_NAME
        self.temp, self.cwd, self.record = base / "temp", base / "cwd", base / "record.ndjson"
        for path in (self.temp, self.cwd):
            path.mkdir(parents=True)
        self.provider = b"provider " * 1000
        self.zip = _bundle(program, self.provider)
        self.script = _module().render(self.zip, tag=TAG, mirror=mirror.url, platform=platform, patience=patience)
        self.name = f"serialwrap-share-{VERSION}.ps1"
        self.command = _module().command(self.script, f"{mirror.url}/{self.name}")
        mirror.files = {ZIP_NAME: self.zip, PINNED["file"]: self.provider, self.name: self.script}

    def env(self, extra: dict[str, str]) -> dict[str, str]:
        temp = {name: str(self.temp) for name in ("TMPDIR", "TMP", "TEMP")}
        return {**os.environ, **temp, "SW_FAKE_RECORD": str(self.record), "POWERSHELL_TELEMETRY_OPTOUT": "1", **extra}

    def argv(self, *args: str) -> list[str]:
        """使用者貼上的那一行；`COM5` 換成要給的參數（以 PowerShell 單引號字串表示）。"""
        words = " ".join(a if re.fullmatch(r"[-\w]+", a) else "'" + a.replace("'", "''") + "'" for a in args)
        assert self.command.count(" COM5}") == 1
        line = self.command.replace(" COM5}", f" {words}}}") + ";exit $LASTEXITCODE"
        return [self.shell, "-NoProfile", "-NonInteractive", "-Command", line]

    def run(self, *args: str, before: str = "", **extra: str) -> subprocess.CompletedProcess[bytes]:
        argv = self.argv(*args)
        argv[-1] = before + argv[-1]
        return subprocess.run(argv, env=self.env(extra), cwd=self.cwd, stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=120, check=False)

    def calls(self) -> list[dict[str, Any]]:
        if not self.record.exists():
            return []
        return [json.loads(line) for line in self.record.read_text(encoding="utf-8").splitlines()]

    def left(self) -> list[str]:
        """暫存目錄裡剩下的檔案與目錄（不含 PowerShell 自己的暫存）。"""
        return sorted(p.relative_to(self.temp).as_posix() for p in self.temp.rglob("*") if "serialwrap" in p.parts[len(self.temp.parts)])

    def work(self) -> Path:
        found = [p for p in self.temp.iterdir() if p.name.startswith("serialwrap-share-")]
        assert len(found) == 1, found
        return found[0]


def _text(result: subprocess.CompletedProcess[bytes]) -> str:
    return (result.stdout + result.stderr).decode("utf-8", "replace")


@pytest.fixture
def mirror() -> Iterator[Mirror]:
    server = Mirror()
    try:
        yield server
    finally:
        server.close()


@pytest.fixture
def scene(tmp_path: Path, mirror: Mirror) -> Scene:
    shell = os.environ.get("SW_TEST_PWSH") or shutil.which("pwsh")
    if shell is None:
        pytest.skip("找不到 pwsh；以 SW_TEST_PWSH 指定（GitHub hosted runner 內建）")
    return Scene(tmp_path, mirror, FAKE_POSIX.encode(), shell, platform=PLATFORM_POSIX)


# ── 產生器與靜態 ──────────────────────────────────────────────────────────


def _formal() -> bytes:
    return _module().render(_bundle(b"program", b"provider"), tag=TAG)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_rendered_script_pins_every_download_to_a_fixed_https_url_and_digest() -> None:
    """Z16：腳本內固定版本、位址與摘要；內容完全由發行 zip 與 tag 決定。"""
    bundle = _bundle(b"program", b"provider")
    script = _module().render(bundle, tag=TAG)
    assert script == _module().render(bundle, tag=TAG)
    text = script.decode("utf-8-sig")
    assert "@@" not in text
    assert set(re.findall(r"https?://[^\s'\"]+", text)) == {
        f"https://github.com/hamanpaul/serialwrap/releases/download/{TAG}/{ZIP_NAME}", PINNED["url"],
    }
    for data in (bundle, b"provider", *(b"program" + f"\n# {name}\n".encode() for name in PROGRAMS)):
        assert _sha(data) in text


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_formal_script_cannot_be_redirected_and_changes_no_system_setting() -> None:
    text = _formal().decode("utf-8-sig")
    assert set(re.findall(r"\$env:(\w+)", text)) <= {"OS"}, "下載來源與摘要不可由環境變數改變"
    assert not re.search(r"(?m)^\s*param\s*\(", text)
    for banned in ("Invoke-Expression", "iex ", "Set-ExecutionPolicy", "RunAs", "New-Service", "schtasks", "Set-ItemProperty",
                   "HKLM", "HKCU", "SecurityProtocol", "ServerCertificateValidationCallback", "SetEnvironmentVariable"):
        assert banned.lower() not in text.lower(), banned


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_the_place_of_the_share_does_not_depend_on_the_environment() -> None:
    """兩個視窗的 TEMP 不同時也要看到同一場分享；暫存目錄只用來找舊版留下的分享。"""
    place = _function("Get-WorkRoot")
    assert "ProfileList" in place and "$Me" in place
    for changeable in ("GetTempPath", "$env:", "GetFolderPath", "GetEnvironmentVariable", "ExpandEnvironmentVariables"):
        assert changeable.lower() not in place.lower(), changeable
    assert "GetTempPath" in _function("Get-OldRoot")


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_formal_script_avoids_syntax_missing_from_windows_powershell() -> None:
    """Windows 內建的是 PowerShell 5.1：需要 BOM 才會以 UTF-8 讀中文，也沒有 7.x 的運算子。"""
    script = _formal()
    assert script.startswith(b"\xef\xbb\xbf")
    code = re.sub(r"#.*", "", script.decode("utf-8-sig"))
    for newer in (r"\?\?", r"\?\.", r"&&", r"\|\|", r"\s\?\s[^\n]*\s:\s", r"\bclean\s*\{", r"-Parallel", r"AsHashtable", r"UnixFileMode"):
        assert not re.search(newer, code), newer


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_command_is_one_line_with_the_digest_of_the_script_it_runs() -> None:
    script = _formal()
    url = _module().url(TAG, _module().asset_name(VERSION))
    line = _module().command(script, url)
    assert "\n" not in line and url in line and _sha(script) in line.lower()
    assert url == f"https://github.com/hamanpaul/serialwrap/releases/download/{TAG}/serialwrap-share-{VERSION}.ps1"
    assert not re.search(r"\b(iex|irm|iwr)\b|Invoke-Expression", line, re.I), "核對與執行必須是同一份 bytes"
    text = _module().notes(script, TAG)
    assert line in text and line.replace(" COM5}", " -Stop}") in text


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_renderer_accepts_the_share_record_written_by_the_builder() -> None:
    """正式建包程式刻意不把下載檔名寫進 manifest；檔名由固定位址得知（V053-1e4bead-1）。"""
    manifest = _manifest(b"program", b"provider")
    assert set(manifest["components"]["share"]["provider"]) == {"name", "version", "url", "sha256", "license"}
    text = _module().render(_bundle(b"program", b"provider", manifest=manifest), tag=TAG).decode("utf-8-sig")
    [tunnel] = re.findall(r"(?m)^\$Tunnel = @\{ Name = '([^']*)'; Url = '([^']*)'; Sha256 = '([^']*)' \}$", text)
    assert tunnel == (PINNED["file"], PINNED["url"], _sha(b"provider"))


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_renderer_refuses_a_bundle_whose_share_record_is_incomplete_or_wrong() -> None:
    manifest = _manifest(b"program", b"provider")
    good = manifest["components"]["share"]
    release = PINNED["url"].rsplit("/", 1)[0]
    broken: list[dict[str, Any]] = [
        {},
        {"share": {"helper": good["helper"]}},
        {"share": {**good, "helper": {**good["helper"], "sha256": "0" * 64}}},
        {"share": {**good, "provider": {**good["provider"], "url": "http://example.invalid/cloudflared.exe"}}},
        {"share": {**good, "provider": {**good["provider"], "sha256": "not-a-digest"}}},
        # 位址本身含引號，以及位址合格但最後一段不能當檔名。
        *({"share": {**good, "provider": {**good["provider"], "url": f"{release}/{name}"}}}
          for name in ("x'; calc; '.exe", "", "..", ".hidden", "-x.exe")),
    ]
    _module().render(_bundle(b"program", b"provider", manifest=manifest), tag=TAG)
    for components in broken:
        with pytest.raises(ValueError, match="URL|NAME|SHA256|https|helper"):
            _module().render(_bundle(b"program", b"provider", manifest={**manifest, "components": components}), tag=TAG)
    for tag in ("v1.2.3", "main", f"{TAG}'"):
        with pytest.raises(ValueError):
            _module().render(_bundle(b"program", b"provider"), tag=tag)


# ── 假環境：真的執行產生的一行命令 ────────────────────────────────────────


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_one_line_runs_the_verified_programs_and_leaves_nothing_behind(scene: Scene) -> None:
    result = scene.run("COM5", "--profile", "op3-template", "--baud", "115200", "--keep-log", 'C:\\我的 紀錄\\a"b.log\\')
    assert result.returncode == 0, _text(result)
    [call] = scene.calls()
    assert call["argv"] == ["share", "COM5", "--profile", "op3-template", "--baud", "115200", "--keep-log", 'C:\\我的 紀錄\\a"b.log\\']
    assert ODD_NAME in call["dir"]
    assert call["held"] == [*PROGRAMS, "cloudflared.exe"], "執行期間每個檔案都要由核對過的 handle 持有"
    assert scene.mirror.hits == [scene.name, ZIP_NAME, PINNED["file"]]
    assert scene.left() == [scene.work().name], "結束後不留執行檔"
    assert result.stdout == b"", "進度只寫 stderr，不混進 --json 的輸出"


def _runs_where_the_user_is(scene: Scene, tmp_path: Path) -> None:
    """PowerShell 的 cd 不改變行程的工作目錄；相對的 --keep-log 必須落在使用者看到的那個目錄。"""
    here = tmp_path / "目前 目錄"
    here.mkdir()
    result = scene.run("COM5", "--keep-log", "rx.txt", before=f"Set-Location -LiteralPath '{here}';")
    assert result.returncode == 0, _text(result)
    assert Path(scene.calls()[-1]["cwd"]).resolve() == here.resolve()


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_relative_paths_are_resolved_where_the_user_is(scene: Scene, tmp_path: Path) -> None:
    _runs_where_the_user_is(scene, tmp_path)


def _adds_tls12_to_an_old_default(scene: Scene) -> None:
    """較舊的 .NET 預設只有 TLS 1.0，連不上 GitHub；補上 1.2。由系統決定（0）時維持不變，不替使用者縮小範圍。"""
    for before, after in (("Tls", 192 | 3072), ("SystemDefault", 0)):
        argv = scene.argv("COM5")
        shown = ";[Console]::Error.WriteLine('tls=' + [int][Net.ServicePointManager]::SecurityProtocol)"
        argv[-1] = f"[Net.ServicePointManager]::SecurityProtocol='{before}';" + argv[-1].replace(";exit ", shown + ";exit ")
        result = subprocess.run(argv, env=scene.env({}), cwd=scene.cwd, stdin=subprocess.DEVNULL, capture_output=True, timeout=120, check=False)
        assert result.returncode == 0, _text(result)
        assert re.findall(r"tls=(\d+)", _text(result)) == [str(after)], before


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_old_tls_default_is_extended_for_the_download_only_when_needed(scene: Scene) -> None:
    _adds_tls12_to_an_old_default(scene)


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_exit_code_of_the_share_is_passed_through(scene: Scene) -> None:
    result = scene.run("COM5", SW_FAKE_EXIT="3")
    assert result.returncode == 3, _text(result)
    assert scene.left() == [scene.work().name]


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("which", ["script", "bundle", "provider"])
@pytest.mark.parametrize("how", ["changed", "cut", "missing"])
def test_bad_download_runs_nothing_and_leaves_no_partial_files(scene: Scene, which: str, how: str) -> None:
    """Z16：摘要不符、下載中斷或缺檔時，不執行任何下載物，也不留半成品。"""
    name = {"script": scene.name, "bundle": ZIP_NAME, "provider": PINNED["file"]}[which]
    if how == "changed":
        scene.mirror.files[name] = scene.mirror.files[name][:-1] + b"!"
    elif how == "cut":
        scene.mirror.cut.add(name)
    else:
        del scene.mirror.files[name]
    result = scene.run("COM5")
    assert result.returncode != 0 and scene.calls() == [], _text(result)
    assert scene.left() == [], "還沒全部核對之前不得寫入任何檔案"
    if how == "changed":
        assert "SHA-256" in _text(result)


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_failure_while_writing_the_bundle_cleans_up_what_it_wrote(tmp_path: Path, mirror: Mirror, scene: Scene) -> None:
    broken = PLATFORM_POSIX.replace("function New-ProgramFile([string]$Path) {",
                                    "function New-ProgramFile([string]$Path) {\n    if ($Path.EndsWith('cloudflared.exe')) { throw '磁碟已滿' }")
    failing = Scene(tmp_path / "again", mirror, FAKE_POSIX.encode(), scene.shell, platform=broken)
    result = failing.run("COM5")
    assert result.returncode != 0 and "磁碟已滿" in _text(result) and failing.calls() == []
    assert failing.left() == [failing.work().name]


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_matching_local_copies_work_offline_and_wrong_ones_are_not_used(scene: Scene) -> None:
    (scene.cwd / ZIP_NAME).write_bytes(scene.zip)
    (scene.cwd / PINNED["file"]).write_bytes(b"old version")
    assert scene.run("COM5").returncode == 0
    assert scene.mirror.hits == [scene.name, PINNED["file"]]
    (scene.cwd / PINNED["file"]).write_bytes(scene.provider)
    scene.mirror.hits.clear()
    assert scene.run("COM5").returncode == 0
    assert scene.mirror.hits == [scene.name] and len(scene.calls()) == 2


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_unsettled_log_keeps_the_programs_and_stop_reuses_them_offline(scene: Scene) -> None:
    """RX 紀錄還沒處置時保留執行檔；`-Stop` 核對後直接重用，處置完才清掉。"""
    result = scene.run("COM5", SW_FAKE_MODE="pending")
    assert result.returncode == 0 and "-Stop" in _text(result), _text(result)
    [bundle] = [p for p in scene.work().iterdir() if p.is_dir()]
    assert re.fullmatch(r"bundle-[0-9a-f]{32}", bundle.name)
    scene.mirror.hits.clear()
    del scene.mirror.files[ZIP_NAME]
    result = scene.run("-Stop", "--discard-log")
    assert result.returncode == 0, _text(result)
    assert scene.calls()[-1]["argv"] == ["share", "stop", "--discard-log"] and scene.calls()[-1]["dir"] == str(bundle)
    assert scene.mirror.hits == [scene.name]
    assert scene.left() == [scene.work().name]


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_stop_does_not_run_a_kept_program_that_was_changed(scene: Scene) -> None:
    scene.run("COM5", SW_FAKE_MODE="pending")
    [bundle] = [p for p in scene.work().iterdir() if p.is_dir()]
    (bundle / "serialwrap-share.exe").write_bytes(b"changed")
    result = scene.run("-Stop", "--discard-log")
    assert result.returncode == 0, _text(result)
    assert scene.calls()[-1]["dir"] != str(bundle)
    assert scene.left() == [scene.work().name]


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_stop_without_a_share_downloads_nothing(scene: Scene) -> None:
    result = scene.run("-Stop")
    assert result.returncode == 0 and scene.left() == [], _text(result)
    assert scene.mirror.hits == [scene.name] and scene.calls() == []


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_a_share_left_in_the_old_place_is_stopped_and_its_programs_removed(scene: Scene) -> None:
    """舊版的工作目錄在暫存目錄：那裡還有分享記錄時，`-Stop` 不得說沒有分享。"""
    old = scene.temp / "old" / "serialwrap-share-test"
    stale = old / f"bundle-{'a' * 32}"
    stale.mkdir(parents=True)
    (stale / "serialwrap.exe").write_bytes(b"old")
    (old / "journal.json").write_text("{}", encoding="utf-8")
    result = scene.run("-Stop", "--discard-log", SW_FAKE_SETTLES=str(old / "journal.json"))
    assert result.returncode == 0, _text(result)
    assert [call["argv"] for call in scene.calls()] == [["share", "stop", "--discard-log"]], _text(result)
    assert not stale.exists() and scene.work().name == "serialwrap-share-test"
    result = scene.run("-Stop")
    assert "沒有進行中" in _text(result) and len(scene.calls()) == 1


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("which", ["serialwrap-share-test", "old/serialwrap-share-test"])
def test_a_place_that_cannot_be_checked_is_never_reported_as_no_share(scene: Scene, which: str) -> None:
    place = scene.temp / which
    place.mkdir(parents=True)
    (place / "journal.json").write_text("{}", encoding="utf-8")
    place.chmod(0)
    try:
        if os.access(place, os.X_OK):
            pytest.skip("root 不受目錄權限限制，無法模擬")
        result = scene.run("-Stop")
    finally:
        place.chmod(0o700)
    assert result.returncode != 0 and "沒有進行中" not in _text(result) and scene.calls() == [], _text(result)
    # 錯誤文字會依視窗寬度折行並加上顏色與框線。
    said = re.sub(r"\x1b\[[0-9;]*m|[\s|]", "", _text(result))
    assert "無法確認" in said and "".join(str(place).split()) in said, _text(result)


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_leftover_programs_are_removed_without_touching_anything_else(scene: Scene, tmp_path: Path) -> None:
    """Z17：前一次被強制結束留下的執行檔會清掉；不認得的名稱、多出的檔案與連結指到的內容都保留。"""
    work = scene.temp / "serialwrap-share-test"
    stale, extra, alien = work / f"bundle-{'a' * 32}", work / f"bundle-{'b' * 32}", work / "bundle-mine"
    for path in (stale, extra, alien):
        path.mkdir(parents=True)
        (path / "serialwrap.exe").write_bytes(b"old")
    (extra / "notes.txt").write_text("使用者的檔案", encoding="utf-8")
    # 沒有分享記錄可對應的世代目錄：來歷不明，不能擋住清理，也不能刪。
    (work / ("d" * 32)).mkdir()
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "serialwrap.exe").write_bytes(b"not ours")
    (work / f"bundle-{'c' * 32}").symlink_to(outside, target_is_directory=True)
    result = scene.run("-Stop")
    assert result.returncode == 0, _text(result)
    assert not stale.exists()
    assert (extra / "notes.txt").read_text(encoding="utf-8") == "使用者的檔案"
    assert (alien / "serialwrap.exe").read_bytes() == b"old" and (work / ("d" * 32)).is_dir()
    assert (outside / "serialwrap.exe").read_bytes() == b"not ours"
    assert scene.mirror.hits == [scene.name]


@contextlib.contextmanager
def _using(path: Path) -> Iterator[None]:
    """模擬另一個程式正在使用檔案。"""
    import fcntl

    with path.open("rb") as handle:
        fcntl.flock(handle, fcntl.LOCK_SH)
        yield


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_programs_in_use_are_left_whole_and_removed_next_time(scene: Scene) -> None:
    stale = scene.temp / "serialwrap-share-test" / f"bundle-{'a' * 32}"
    stale.mkdir(parents=True)
    for name in PROGRAMS:
        (stale / name).write_bytes(b"old")
    with _using(stale / "serialwrap-share.exe"):
        assert scene.run("-Stop").returncode == 0
        assert sorted(p.name for p in stale.iterdir()) == sorted(PROGRAMS), "任一檔案使用中就整包不動"
    assert scene.run("-Stop").returncode == 0
    assert not stale.exists()


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_own_programs_still_in_use_are_waited_for_before_cleanup(scene: Scene) -> None:
    """另一個視窗的 share stop 仍在執行同一份檔案時，等它結束才清掉。"""
    process = subprocess.Popen(scene.argv("COM5"), env=scene.env({"SW_FAKE_MODE": "interrupt"}), cwd=scene.cwd,
                               stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
    try:
        assert process.stdout is not None and process.stdout.readline() == b"ready\n"
        [bundle] = [p for p in scene.work().iterdir() if p.is_dir()]
        with _using(bundle / "serialwrap.exe"):
            os.killpg(process.pid, signal.SIGINT)
            deadline = time.monotonic() + 30
            while len(scene.calls()) < 2 and time.monotonic() < deadline:
                time.sleep(0.05)
            time.sleep(1.5)
            assert process.poll() is None and bundle.exists()
        process.communicate(timeout=60)
        assert scene.left() == [scene.work().name]
    finally:
        if process.poll() is None:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate(timeout=10)


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_second_window_returns_at_once_and_stop_ends_both(scene: Scene) -> None:
    """分享進行中：另一個視窗再執行一次不會空等，也不動執行中的檔案；`-Stop` 重用同一份，最後由原視窗清掉。"""
    first = subprocess.Popen(scene.argv("COM5"), env=scene.env({"SW_FAKE_MODE": "running"}), cwd=scene.cwd,
                             stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
    try:
        assert first.stdout is not None and first.stdout.readline() == b"ready\n"
        [bundle] = [p for p in scene.work().iterdir() if p.is_dir()]
        begun = time.monotonic()
        assert scene.run("COM5").returncode == 0
        assert time.monotonic() - begun < 10, "不得等待原視窗結束"
        assert first.poll() is None and sorted(p.name for p in bundle.iterdir()) == sorted([*PROGRAMS, "cloudflared.exe"])
        assert scene.run("-Stop", "--discard-log").returncode == 0
        first.communicate(timeout=60)
        assert [call["dir"] for call in scene.calls()] == [str(bundle)] * 3
        assert scene.mirror.hits.count(ZIP_NAME) == 1 and scene.left() == [scene.work().name]
    finally:
        if first.poll() is None:
            os.killpg(first.pid, signal.SIGKILL)
            first.communicate(timeout=10)


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_ctrl_c_waits_for_the_share_to_finish_before_removing_its_programs(scene: Scene) -> None:
    process = subprocess.Popen(scene.argv("COM5"), env=scene.env({"SW_FAKE_MODE": "interrupt"}), cwd=scene.cwd,
                               stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
    try:
        assert process.stdout is not None and process.stdout.readline() == b"ready\n"
        os.killpg(process.pid, signal.SIGINT)
        process.communicate(timeout=60)
    finally:
        if process.poll() is None:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate(timeout=10)
    assert scene.calls()[-1] == {"stopped": sorted([*PROGRAMS, "cloudflared.exe"])}, "分享收尾時執行檔必須還在"
    assert scene.left() == [scene.work().name]


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_work_directory_that_is_not_private_is_refused_before_anything_runs(scene: Scene, tmp_path: Path) -> None:
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    (scene.temp / "serialwrap-share-test").symlink_to(elsewhere, target_is_directory=True)
    result = scene.run("COM5")
    assert result.returncode != 0 and scene.calls() == [], _text(result)
    assert list(elsewhere.iterdir()) == []


# ── 原生 Windows ──────────────────────────────────────────────────────────

FAKE_WINDOWS = r'''
using System; using System.IO; using System.Linq; using System.Text;
static class Fake {
    static string Q(string s) { return "\"" + s.Replace("\\", "\\\\").Replace("\"", "\\\"") + "\""; }
    static int Main(string[] args) {
        string here = AppDomain.CurrentDomain.BaseDirectory.TrimEnd('\\'), root = Path.GetDirectoryName(here);
        string[] held = Directory.GetFiles(here).Where(f => {
            try { using (File.Open(f, FileMode.Open, FileAccess.ReadWrite, FileShare.ReadWrite | FileShare.Delete)) return false; }
            catch (IOException) { return true; } catch (UnauthorizedAccessException) { return true; }
        }).Select(Path.GetFileName).ToArray();
        File.AppendAllText(Environment.GetEnvironmentVariable("SW_FAKE_RECORD"),
            "{\"argv\":[" + string.Join(",", args.Select(Q)) + "],\"dir\":" + Q(here) + ",\"held\":[" + string.Join(",", held.Select(Q)) + "],\"cwd\":" + Q(Environment.CurrentDirectory) + "}\n",
            new UTF8Encoding(false));
        string journal = Path.Combine(root, "journal.json");
        if (args.Length > 1 && args[1] == "stop") File.Delete(journal);
        else if (Environment.GetEnvironmentVariable("SW_FAKE_MODE") == "pending") File.WriteAllText(journal, "{}");
        return int.Parse(Environment.GetEnvironmentVariable("SW_FAKE_EXIT") ?? "0");
    }
}
'''


@pytest.fixture(params=["powershell", "pwsh"])
def native(request: pytest.FixtureRequest, tmp_path: Path, mirror: Mirror) -> Scene:
    shell = shutil.which(request.param)
    if shell is None:
        if request.param == "powershell":
            pytest.fail("Windows 內建的 powershell.exe 不存在")
        shell = shutil.which("powershell")
    assert shell is not None
    source, program = tmp_path / "fake.cs", tmp_path / "fake.exe"
    source.write_text(FAKE_WINDOWS, encoding="utf-8-sig")
    compiler = Path(os.environ["SystemRoot"]) / "Microsoft.NET" / "Framework64" / "v4.0.30319" / "csc.exe"
    subprocess.run([str(compiler), "/nologo", f"/out:{program}", str(source)], check=True, capture_output=True, timeout=120)
    # 正式的工作目錄每位使用者只有一個，可能正有真的分享；只把位置換到本測試的暫存目錄，其餘平台區段照舊。
    place = "function Get-WorkRoot { return [IO.Path]::Combine([IO.Path]::GetTempPath(), \"serialwrap-share-$Me\") }\n"
    old = "function Get-OldRoot { return [IO.Path]::Combine([IO.Path]::GetTempPath(), 'old', \"serialwrap-share-$Me\") }\n"
    platform = _region().replace(_function("Get-WorkRoot"), place).replace(_function("Get-OldRoot"), old)
    return Scene(tmp_path, mirror, program.read_bytes(), shell, platform=platform)


@pytest.mark.windows_native
@pytest.mark.process_rpc
class TestNativeWindows:
    """未替換平台區段的腳本；需要原生 Windows，由編排者以 win-pytest.sh 執行。"""

    def test_one_line_runs_the_verified_programs_and_leaves_nothing_behind(self, native: Scene) -> None:
        result = native.run("COM5", "--profile", "op3-template", "--keep-log", "C:\\我的 紀錄\\a.log")
        assert result.returncode == 0, _text(result)
        [call] = native.calls()
        assert call["argv"] == ["share", "COM5", "--profile", "op3-template", "--keep-log", "C:\\我的 紀錄\\a.log"]
        assert sorted(call["held"]) == sorted([*PROGRAMS, "cloudflared.exe"]), "執行期間不得被改寫"
        assert native.left() == [native.work().name]

    def test_the_place_is_the_same_in_every_window_of_the_user(self, native: Scene, tmp_path: Path) -> None:
        """與 `serialwrap share` 相同：作業系統依使用者查出的設定檔目錄，改環境變數不會變。"""
        import ctypes
        from ctypes import wintypes

        token, size = wintypes.HANDLE(), wintypes.DWORD(32768)
        text = ctypes.create_unicode_buffer(size.value)
        ctypes.windll.kernel32.GetCurrentProcess.restype = wintypes.HANDLE
        assert ctypes.windll.advapi32.OpenProcessToken(wintypes.HANDLE(ctypes.windll.kernel32.GetCurrentProcess()), 8, ctypes.byref(token))
        assert ctypes.windll.userenv.GetUserProfileDirectoryW(token, text, ctypes.byref(size))
        ctypes.windll.kernel32.CloseHandle(token)
        moved = {name: str(tmp_path) for name in ("TEMP", "TMP", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "HOMEPATH")}
        ask = _region() + "\n[Console]::OutputEncoding=[Text.Encoding]::UTF8;[Console]::Out.Write((Get-WorkRoot))"
        script = tmp_path / "ask.ps1"
        script.write_text(ask, encoding="utf-8-sig")
        for extra in ({}, moved):
            line = f"&([scriptblock]::Create([IO.File]::ReadAllText('{script}')))"
            done = subprocess.run([native.shell, "-NoProfile", "-NonInteractive", "-Command", line], env={**os.environ, **extra},
                                  capture_output=True, timeout=60, check=True)
            place = Path(done.stdout.decode("utf-8"))
            assert place.parent == Path(text.value) / "AppData" / "Local", place
            assert re.fullmatch(r"serialwrap-share-S-1-[\d-]+", place.name), place

    def test_relative_paths_are_resolved_where_the_user_is(self, native: Scene, tmp_path: Path) -> None:
        _runs_where_the_user_is(native, tmp_path)

    def test_old_tls_default_is_extended_for_the_download_only_when_needed(self, native: Scene) -> None:
        _adds_tls12_to_an_old_default(native)

    @pytest.mark.parametrize("which", [ZIP_NAME, PINNED["file"]])
    def test_bad_download_runs_nothing_and_leaves_no_partial_files(self, native: Scene, which: str) -> None:
        native.mirror.files[which] = native.mirror.files[which][:-1] + b"!"
        result = native.run("COM5")
        assert result.returncode != 0 and native.calls() == [], _text(result)
        assert native.left() == []

    def test_kept_programs_are_private_to_the_user_and_stop_reuses_them(self, native: Scene) -> None:
        assert native.run("COM5", SW_FAKE_MODE="pending").returncode == 0
        [bundle] = [p for p in native.work().iterdir() if p.is_dir()]
        for path in (native.work(), bundle, bundle / "serialwrap.exe"):
            literal = str(path).replace("'", "''")
            query = (f"$a=Get-Acl -LiteralPath '{literal}';$t=[Security.Principal.SecurityIdentifier];"
                     "$a.GetOwner($t).Value;$a.GetAccessRules($true,$true,$t)|%{$_.IdentityReference.Value};"
                     "'me='+[Security.Principal.WindowsIdentity]::GetCurrent().User.Value")
            lines = subprocess.run([native.shell, "-NoProfile", "-Command", query], check=True, capture_output=True, timeout=60).stdout.decode().split()
            me = lines[-1].removeprefix("me=")
            assert lines[0] == me and set(lines[1:-1]) <= {me, "S-1-5-18", "S-1-5-32-544"}, lines
        native.mirror.hits.clear()
        result = native.run("-Stop", "--discard-log")
        assert result.returncode == 0, _text(result)
        assert native.calls()[-1]["argv"] == ["share", "stop", "--discard-log"] and native.mirror.hits == [native.name]
        assert native.left() == [native.work().name]

    def test_running_program_keeps_its_bundle_whole(self, native: Scene, tmp_path: Path) -> None:
        native.run("COM5", SW_FAKE_MODE="pending")
        [bundle] = [p for p in native.work().iterdir() if p.is_dir()]
        (native.work() / "journal.json").unlink()
        shutil.copyfile(Path(os.environ["SystemRoot"]) / "System32" / "PING.EXE", bundle / "serialwrap-share.exe")
        running = subprocess.Popen([str(bundle / "serialwrap-share.exe"), "-n", "120", "127.0.0.1"], stdout=subprocess.DEVNULL)
        try:
            assert native.run("-Stop").returncode == 0
            assert sorted(p.name for p in bundle.iterdir()) == sorted([*PROGRAMS, "cloudflared.exe"])
        finally:
            running.kill()
            running.wait(timeout=10)
        assert native.run("-Stop").returncode == 0
        assert not bundle.exists()
