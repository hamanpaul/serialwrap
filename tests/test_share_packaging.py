"""發行 bundle 納入分享用執行檔（issue 414 W6）：鉤子檢查、manifest、授權、體積、安裝後的位置與隧道程式的固定版本。"""
from __future__ import annotations

import hashlib
import importlib
import json
import re
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts" / "rust"
sys.path.insert(0, str(SCRIPTS))
sys.path.insert(0, str(Path(__file__).resolve().parent))

pytestmark = pytest.mark.posix_only

PROVIDER = ROOT / "tools" / "share" / "provider.json"
SCHEMA = ROOT / "contracts" / "release_manifest.schema.json"
SHARE_NAMES = ("serialwrap-share", "serialwrap-share.exe", "serialwrap-share-client", "serialwrap-share-client.exe")


def _code(path: Path) -> str:
    """去掉註解，只看實際會執行的內容。"""
    text = re.sub(r"<#.*?#>", "", path.read_text(encoding="utf-8-sig"), flags=re.S)
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


# ---- 測試鉤子 ----


@pytest.mark.parametrize("name", SHARE_NAMES)
@pytest.mark.memory_only
def test_share_binaries_may_only_contain_the_common_parity_hook(tmp_path: Path, name: str) -> None:
    checker = importlib.import_module("check_test_hook_markers")
    binary = tmp_path / name
    binary.write_bytes(b"\0SERIALWRAP_TEST_SYSTEM_CONFIG_PATH\0")
    assert checker.inspect_binary(binary) == []
    for hook in ("SERIALWRAP_TEST_SHARE_SITE", "SERIALWRAP_TEST_SHARE_PROVIDER", "SERIALWRAP_TEST_DEVICE_ALLOWLIST"):
        binary.write_bytes(b"\0SERIALWRAP_TEST_SYSTEM_CONFIG_PATH\0" + hook.encode() + b"\0")
        assert checker.inspect_binary(binary) == [hook], "分享用執行檔不得帶著測試專用的位置或裝置設定出貨"


@pytest.mark.memory_only
def test_unknown_binaries_get_no_hook_exemption(tmp_path: Path) -> None:
    checker = importlib.import_module("check_test_hook_markers")
    binary = tmp_path / "serialwrap-other"
    binary.write_bytes(b"\0SERIALWRAP_TEST_SYSTEM_CONFIG_PATH\0")
    assert checker.inspect_binary(binary) == ["SERIALWRAP_TEST_SYSTEM_CONFIG_PATH"]


# ---- 隧道程式：版本、來源與摘要只有一份 ----


@pytest.mark.memory_only
def test_provider_is_pinned_once_and_matches_the_helper() -> None:
    provider = json.loads(PROVIDER.read_text(encoding="utf-8"))
    assert set(provider) == {"name", "version", "file", "url", "sha256", "license"}
    assert provider["name"] == "cloudflared" and provider["license"] == "Apache-2.0"
    assert re.fullmatch(r"[0-9a-f]{64}", provider["sha256"])
    # 網址固定版本，不得是 latest 或分支。
    assert provider["url"] == (
        f"https://github.com/cloudflare/cloudflared/releases/download/{provider['version']}/{provider['file']}"
    )
    source = (ROOT / "crates/sw-share/src/host/native.rs").read_text(encoding="utf-8")
    assert re.search(r'PROVIDER_VERSION: &str = "([^"]+)"', source).group(1) == provider["version"]
    assert re.search(r'PROVIDER_SHA256: &str = "([^"]+)"', source).group(1) == provider["sha256"]


# ---- manifest ----


def _share_schema() -> dict:
    schema = json.loads(SCHEMA.read_text(encoding="utf-8"))
    return schema["properties"]["components"]["properties"]["share"]


@pytest.mark.memory_only
def test_manifest_schema_describes_the_share_component() -> None:
    jsonschema = pytest.importorskip("jsonschema")
    schema = _share_schema()
    provider = {k: v for k, v in json.loads(PROVIDER.read_text(encoding="utf-8")).items() if k != "file"}
    validator = jsonschema.validators.validator_for(schema)(schema)
    helper = {"path": "bin/serialwrap-share.exe", "sha256": "a" * 64}
    assert not list(validator.iter_errors({"helper": helper, "provider": provider}))
    assert not list(validator.iter_errors({"helper": {**helper, "path": "bin/serialwrap-share-client"}}))
    for bad in (
        {}, {"helper": {**helper, "path": "../serialwrap-share.exe"}}, {"helper": {**helper, "sha256": "x"}},
        {"helper": helper, "provider": {**provider, "url": "http://example.invalid/cloudflared.exe"}},
        {"helper": helper, "provider": {k: v for k, v in provider.items() if k != "sha256"}},
        {"helper": helper, "other": 1},
    ):
        assert list(validator.iter_errors(bad)), bad


@pytest.mark.memory_only
def test_share_component_is_optional_for_older_manifests() -> None:
    schema = json.loads(SCHEMA.read_text(encoding="utf-8"))
    assert "share" not in schema["properties"]["components"]["required"], "0.5.2 以前的 manifest 仍須通過"
    assert schema["x-catalog-revision"] == 5


# ---- Linux 與 Windows 建包 ----


@pytest.mark.memory_only
def test_linux_release_bundle_carries_the_share_client() -> None:
    code = _code(SCRIPTS / "mkbundle.sh")
    # 獨立一次 cargo：與主執行檔同次建置會合併 feature，讓 CLI 帶上不需要的引擎。
    build = re.search(r"^SHARE_BUILD_ARGS=\(build -p sw-share --bin serialwrap-share-client\)$", code, re.M)
    assert build is not None
    assert "test-fakes" not in "\n".join(line for line in code.splitlines() if "SHARE_BUILD_ARGS" in line)
    assert 'SHARE_BUILD_ARGS+=(--config "target.${TARGET}.rustflags=[${remap_toml}]")' in code
    raw = code.index('check_test_hook_markers.py" --binary "$SHARE_SRC"')
    split = code.index('split_release_symbols "$SHARE_SRC"')
    shipped = code.index('check_test_hook_markers.py" --binary "$SHARE_SRC"', split)
    assert raw < split < shipped, "剝除前後都要核對測試鉤子"
    link = code.index("check_link_profile.py", shipped)
    assert '--binary "$SHARE_SRC" --debug-file "$SYMBOL_STAGE/$SHARE_NAME.debug"' in code[link: link + 400]
    assert link < code.index("assemble_bundle\n"), "核對完才組裝"
    assert 'cp "$SHARE_SRC" "$VERSION_DIR/bin/$SHARE_NAME"' in code
    assert '"share"' in code and '"helper"' in code


@pytest.mark.memory_only
def test_windows_release_bundle_carries_the_share_host() -> None:
    code = _code(SCRIPTS / "mkbundle-windows.ps1")
    assert "$releaseBinaries = @('serialwrap.exe', 'serialwrapd.exe', 'serialwrap-share.exe')" in code
    assert "& cargo build --release --locked @remapConfig -p sw-share --bin serialwrap-share\n" in code
    assert "Split-ReleaseSymbols 'serialwrap-share.exe'" in code
    link = code[code.index("$linkArgs = @("): code.index("'連結設定核對'")]
    assert "'serialwrap-share.exe')" in link and "'serialwrap-share.exe.debug')" in link
    # 只放版本根；安裝根 bin\ 仍只有兩支主執行檔。
    assert "Copy-Item -LiteralPath (Join-Path $SymbolStage 'serialwrap-share.exe') -Destination (Join-Path $VBin 'serialwrap-share.exe') -Force" in code
    assert re.search(r"foreach \(\$name in 'serialwrap\.exe', 'serialwrapd\.exe'\) \{", code)


def _windows_version_dir(tmp_path: Path) -> Path:
    version_dir = tmp_path / "versions" / "9.9.9"
    (version_dir / "bin").mkdir(parents=True)
    (version_dir / "bin" / "serialwrap-share.exe").write_bytes(b"share-host")
    return version_dir


@pytest.mark.memory_only
def test_windows_manifest_records_helper_and_provider(tmp_path: Path) -> None:
    helper = importlib.import_module("mkbundle_windows")
    version_dir = _windows_version_dir(tmp_path)
    record = helper._share_manifest_record(version_dir, ROOT)
    provider = json.loads(PROVIDER.read_text(encoding="utf-8"))
    assert record == {
        "helper": {"path": "bin/serialwrap-share.exe", "sha256": hashlib.sha256(b"share-host").hexdigest()},
        "provider": {key: provider[key] for key in ("name", "version", "url", "sha256", "license")},
    }
    (version_dir / "bin" / "serialwrap-share.exe").unlink()
    with pytest.raises(SystemExit, match="serialwrap-share.exe"):
        helper._share_manifest_record(version_dir, ROOT)


@pytest.mark.memory_only
def test_windows_validator_requires_a_matching_share_component(tmp_path: Path) -> None:
    helper = importlib.import_module("mkbundle_windows")
    version_dir = _windows_version_dir(tmp_path)
    record = helper._share_manifest_record(version_dir, ROOT)

    def problems(component: object) -> list[str]:
        errors: list[str] = []
        helper._validate_share_record(version_dir, component, ROOT, errors)
        return errors

    assert problems(record) == []
    assert problems(None), "新版 bundle 一定要有這個區段"
    assert problems({"helper": record["helper"]}), "Windows 一定要記下隧道程式的固定版本"
    assert problems({**record, "provider": {**record["provider"], "sha256": "0" * 64}})
    assert problems({**record, "helper": {**record["helper"], "sha256": "0" * 64}})
    (version_dir / "bin" / "cloudflared.exe").write_bytes(b"MZ")
    assert any("cloudflared" in e for e in problems(record)), "隧道程式由使用者端下載核對，不隨安裝包散布"


# ---- 授權、體積與連結設定 ----


@pytest.mark.memory_only
def test_license_lists_cover_the_share_binaries() -> None:
    licenses = importlib.import_module("third_party_licenses")
    assert licenses.PLATFORMS["linux"][1]["sw-share"] == ("serialwrap-share-client", ())
    assert licenses.PLATFORMS["windows"][1]["sw-share"] == ("serialwrap-share.exe", ())
    for platform, name in (("linux", "serialwrap-share-client"), ("windows", "serialwrap-share.exe")):
        text = licenses.committed_path(ROOT, platform).read_text(encoding="utf-8")
        for package in ("rustls", "ring", "webpki-roots", "tungstenite", "rcgen"):
            entry = re.search(rf"^{re.escape(package)} \d[^\n]*\n(?:  [^\n]*\n)+", text, re.M)
            assert entry is not None and name in entry[0], (platform, package)
            used_by = re.search(r"用於：([^\n]*)", entry[0])[1].split("、")
            assert used_by == [name], "TLS／WebSocket 只能連入分享用執行檔"


@pytest.mark.memory_only
def test_share_size_is_listed_without_borrowing_the_main_limits(tmp_path: Path) -> None:
    gate = importlib.import_module("bench_v053.size_gate")
    config = gate.load_config()
    assert config["listed"] == {"linux": ["serialwrap-share-client"], "windows": ["serialwrap-share.exe"]}
    assert not {"serialwrap-share-client", "serialwrap-share.exe"} & (set(config["limits"]["linux"]) | set(config["limits"]["windows"]))
    for name in ("serialwrapd", "serialwrap", "serialwrap-share-client"):
        (tmp_path / name).write_bytes(b"x")
    lines: list[str] = []
    sizes = {"serialwrapd": 1, "serialwrap": 1, "serialwrap-share-client": 99_000_000}
    rc = gate.run(tmp_path, sizer=lambda p, cmd: sizes[p.name], out=lines.append)
    assert rc == gate.EXIT_OK
    assert any("serialwrap-share-client" in line and "99,000,000" in line and "沒有上限" in line for line in lines), lines
    # 沒有這支執行檔的基準目錄仍可比較，但要說明。
    (tmp_path / "serialwrap-share-client").unlink()
    lines.clear()
    assert gate.run(tmp_path, sizer=lambda p, cmd: 1, out=lines.append) == gate.EXIT_OK
    assert any("serialwrap-share-client" in line and "沒有" in line for line in lines), lines


@pytest.mark.memory_only
def test_link_profile_covers_the_share_binaries() -> None:
    checker = importlib.import_module("check_link_profile")
    for name in ("serialwrap-share-client", "serialwrap-share.exe"):
        # 符號版本下限與主 CLI 相同，才能在同一個最低系統需求上執行。
        assert checker.ROLES[name] == "serialwrap"


@pytest.mark.memory_only
def test_windows_import_check_includes_the_share_host() -> None:
    assets = importlib.import_module("release_assets")
    plan = {"use_source_scripts": False, "has_symbols": True, "has_com0com": True, "version": "9.9.9"}
    argv = assets.backfill_command("imports", plan, repo_root=ROOT, source_root=ROOT, out=Path("b"))
    assert argv[-1] == str(Path("b") / "versions" / "9.9.9" / "bin" / "serialwrap-share.exe")
    # checkout 目錄名稱含 share 時（例如 feature 分支的 worktree）也只看檔名。
    checkout = Path("work") / "v053-share"
    legacy = assets.backfill_command("imports", {**plan, "has_symbols": False}, repo_root=checkout, source_root=checkout, out=Path("b"))
    assert not any("share" in Path(item).name for item in legacy), "0.5.2 以前的 bundle 沒有這支執行檔"


@pytest.mark.memory_only
def test_smoke_runs_the_share_host_from_the_installed_cli() -> None:
    code = _code(SCRIPTS / "smoke-windows-bundle.ps1")
    # 安裝後的 bin\serialwrap.exe 必須找得到版本目錄內的 helper；只問用法與狀態，不開 COM、不需要隧道程式。
    installed = code.index("share --help")
    assert code.index("setup --on-demand") < installed
    assert "share status" in code[installed:]


@pytest.mark.process_rpc
def test_scripts_stay_parseable_by_bash() -> None:
    done = subprocess.run(["bash", "-n", str(SCRIPTS / "mkbundle.sh")], capture_output=True, text=True, check=False)
    assert done.returncode == 0, done.stderr
