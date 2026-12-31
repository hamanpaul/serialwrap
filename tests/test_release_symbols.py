"""v053 體積 S3：發布執行檔剝除符號、符號檔以 build-id／SHA-256 配對另存成獨立資產。

守門範圍：
- mkbundle（Linux `mkbundle.sh`、Windows `mkbundle-windows.ps1`）在計算程式碼指紋之前剝除符號；
- 符號檔與執行檔的配對（Linux GNU build-id、Windows SHA-256）可驗證，安裝包不含符號檔；
- release.yml 的 tag、RC（promote）、補傳（workflow_dispatch）三條路徑都上傳符號資產並列進 SHA256SUMS，
  而且與 `release_assets.py` 的 RC 資產白名單同名。
"""
from __future__ import annotations

import hashlib
import importlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import zipfile
import zlib
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts" / "rust"))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from release_symbol_fakes import (  # noqa: E402
    build_id_for,
    fake_elf,
    fake_pe,
    write_linux_pair,
    write_windows_pair,
)

pytestmark = [pytest.mark.posix_only]

VERSION = (ROOT / "VERSION").read_text(encoding="utf-8").strip()
MKBUNDLE = ROOT / "scripts" / "rust" / "mkbundle.sh"
MKBUNDLE_WINDOWS = ROOT / "scripts" / "rust" / "mkbundle-windows.ps1"
RELEASE_YML = ROOT / ".github" / "workflows" / "release.yml"
LINUX_BINARIES = ("serialwrap", "serialwrapd")
WINDOWS_BINARIES = ("serialwrap.exe", "serialwrapd.exe", "sw-com0com-helper.exe")


def _symbols():
    return importlib.import_module("release_symbols")


def _assets():
    return importlib.import_module("release_assets")


def _jobs() -> dict:
    return yaml.safe_load(RELEASE_YML.read_text(encoding="utf-8"))["jobs"]


def _job_step(job: str, step_id: str) -> dict:
    for step in _jobs()[job]["steps"]:
        if step.get("id") == step_id:
            return step
    pytest.fail(f"{job} 缺少 id={step_id!r} 的步驟")


def _code(text: str) -> str:
    """去掉 shell／PowerShell 註解行與 PowerShell 區塊註解，只留程式碼。"""
    text = re.sub(r"<#.*?#>", "", text, flags=re.S)
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


# ---- mkbundle 的順序守門 ----


@pytest.mark.memory_only
def test_mkbundle_splits_symbols_before_the_code_fingerprint() -> None:
    code = _code(MKBUNDLE.read_text(encoding="utf-8"))
    assert "--symbols-out" in code, "mkbundle.sh 必須提供 --symbols-out（符號檔另存位置）"
    split = re.search(r"^split_release_symbols\(\) \{\n(?P<body>.*?)^\}", code, re.M | re.S)
    assert split is not None, "mkbundle.sh 缺少 split_release_symbols()"
    body = split.group("body")
    for needle in ("--only-keep-debug", "--strip-all", "--add-gnu-debuglink"):
        assert needle in body, f"split_release_symbols 缺少 {needle}"
    assert body.index("--only-keep-debug") < body.index("--strip-all") < body.index("--add-gnu-debuglink")
    # Stage 2／3：daemon 建好後先剝除，指紋取剝除後的檔案；剝除只在 --release-bundle。
    early_fp = code.index('EARLY_FP="$(sha256sum -- "$DAEMON_SRC"')
    daemon_split = code.index('split_release_symbols "$DAEMON_SRC"')
    assert daemon_split < early_fp, "daemon 必須在計算 EARLY_FP 之前剝除符號"
    guard = code.rfind('if [[ "$RELEASE_BUNDLE" -eq 1 ]]', 0, daemon_split)
    assert guard != -1 and code.rfind("fi\n", guard, daemon_split) == -1, "剝除只能在 --release-bundle 執行"
    assert re.search(r'DAEMON_SRC="\$SYMBOL_STAGE/serialwrapd"', code[daemon_split:early_fp])
    # CLI 在建置後剝除，Stage 1 的 daemon 也在這裡剝除；兩者都要在測試鉤子檢查與組裝之前。
    cli_split = code.index('split_release_symbols "$BIN_SRC"')
    hook_checks = [m.start() for m in re.finditer(r'check_test_hook_markers\.py"', code)]
    assert any(cli_split < pos < code.index("assemble_bundle\n") for pos in hook_checks), (
        "剝除後、組裝前必須再以測試鉤子檢查器掃實際放進 bundle 的執行檔"
    )
    # 測試鉤子檢查不得因剝除而變弱：剝除前先掃 cargo 原檔（含符號表與除錯字串，與剝除前同強度）。
    raw_check = re.search(
        r'check_test_hook_markers\.py" \\\n\s*--binary "\$BIN_SRC" --binary "\$DAEMON_SRC" >&2\n',
        code[code.index('DAEMON_SRC="$BUILD_DIR/serialwrapd"\nCLI_NAME=') : cli_split],
    )
    assert raw_check is not None, "CLI 剝除前必須先以測試鉤子檢查器掃 cargo 原檔"
    stage23_early = code.index('if [[ "$STAGE" == 2 || "$STAGE" == 3 ]]; then\n  (cd "$REPO_ROOT"')
    assert re.search(
        r'check_test_hook_markers\.py" --binary "\$DAEMON_SRC" >&2\n\s*split_release_symbols "\$DAEMON_SRC"',
        code[stage23_early:early_fp],
    ), "Stage 2／3 的 daemon 在指紋前剝除，剝除前也必須先掃 cargo 原檔"
    # 符號檔與 SYMBOLS.json 由共用工具寫出並驗證 build-id；不得寫進版本根（安裝包）。
    assert "release_symbols.py\" write-manifest" in code
    assert "release_symbols.py\" verify-dir" in code


@pytest.mark.memory_only
def test_mkbundle_windows_splits_symbols_before_the_code_fingerprint() -> None:
    code = _code(MKBUNDLE_WINDOWS.read_text(encoding="utf-8-sig"))
    for parameter in ("[string]$SymbolsOut", "[string]$SymbolsZipPath"):
        assert parameter in code, f"mkbundle-windows.ps1 缺少參數 {parameter}"
    split = re.search(r"function Split-ReleaseSymbols\b.*?\n\}", code, re.S)
    assert split is not None, "mkbundle-windows.ps1 缺少 Split-ReleaseSymbols"
    body = split.group(0)
    for needle in ("--only-keep-debug", "--strip-all", "--add-gnu-debuglink"):
        assert needle in body, f"Split-ReleaseSymbols 缺少 {needle}"
    # PE 沒有 build-id：剝除後的執行檔以 .gnu_debuglink 記錄 .debug 的檔名與 CRC32，作為不靠 SYMBOLS.json 的內在配對。
    assert body.index("--only-keep-debug") < body.index("--strip-all") < body.index("--add-gnu-debuglink")
    # 測試鉤子檢查不得因剝除而變弱：validate 只看得到剝除後的 bundle，剝除前先掃 cargo 原檔。
    assert "check_test_hook_markers.py" in body, "Split-ReleaseSymbols 剝除前必須先以共用檢查器掃 cargo 原檔"
    assert body.index("check_test_hook_markers.py") < body.index("--only-keep-debug")
    daemon_split = code.index("Split-ReleaseSymbols 'serialwrapd.exe'")
    fingerprint = code.index("$fingerprint = (Get-Sha256 (Join-Path $SymbolStage 'serialwrapd.exe'))")
    assert daemon_split < fingerprint, "Stage 2 daemon 必須在計算指紋之前剝除符號"
    assert "Split-ReleaseSymbols 'serialwrap.exe'" in code
    assert "Split-ReleaseSymbols 'sw-com0com-helper.exe'" in code
    assert "release_symbols.py') 'write-manifest'" in code or "release_symbols.py'), 'write-manifest'" in code
    assert "--pairing" not in code, "配對方式由平台決定，不得由呼叫端覆寫"


@pytest.mark.memory_only
def test_gate_shared_keeps_symbols_outside_the_shared_evidence_dir() -> None:
    """gate_shared.sh 的候選 bundle 位於共用證據目錄；gate_shared_evidence init 拒絕候選 bundle 以外的內容。

    mkbundle 預設把符號寫到 <--out>-debug（與候選 bundle 同層），所以 gate 必須明確把符號目錄指到共用證據目錄之外。
    """
    code = _code((ROOT / "scripts" / "rust" / "gate_shared.sh").read_text(encoding="utf-8"))
    call = re.search(
        r'bash scripts/rust/mkbundle\.sh \\\n  --release-bundle --stage 2 --profile release --out "\$S24_BUNDLE"(?P<rest>[^\n]*)\n',
        code,
    )
    assert call is not None, "gate_shared.sh 找不到候選 bundle 的 mkbundle 呼叫"
    symbols = re.search(r'--symbols-out "(?P<path>[^"]+)"', call.group("rest"))
    assert symbols is not None, "gate_shared.sh 必須以 --symbols-out 指定符號目錄，不得落在預設的 <--out>-debug"
    path = symbols.group("path")
    assert not path.startswith(("$RUN_DIR", "$S24_BUNDLE", "$OUT_ROOT")), path
    # RC 封裝（publish_rc_assets.sh --linux-symbols）要用同一次建置的符號，符號目錄必須持久，不能放 TMPDIR。
    assert path.startswith("$LOG_DIR/"), path
    assert re.search(r'^LOG_DIR="\$ROOT/target/', code, re.M), "LOG_DIR 必須是 repo target/ 下的持久目錄"


@pytest.mark.memory_only
def test_mkbundle_windows_validator_rejects_symbol_residue() -> None:
    helper = (ROOT / "scripts" / "rust" / "mkbundle_windows.py").read_text(encoding="utf-8")
    assert "debug_residue" in helper, "Windows bundle 驗證必須拒收含除錯區段或符號表的執行檔"


# ---- 配對與殘留檢查（release_symbols） ----


@pytest.mark.memory_only
def test_elf_build_id_and_residue_are_parsed() -> None:
    symbols = _symbols()
    build_id = build_id_for("x")
    assert symbols.elf_build_id(fake_elf(build_id=build_id)) == build_id.hex()
    assert symbols.elf_build_id(fake_elf(build_id=None)) is None
    assert symbols.debug_residue(fake_elf(build_id=build_id)) == []
    assert ".debug_info" in symbols.debug_residue(fake_elf(build_id=build_id, debug=True))
    assert ".symtab" in symbols.debug_residue(fake_elf(build_id=build_id, symtab=True))
    assert symbols.debug_residue(fake_pe()) == []
    assert ".debug_info" in symbols.debug_residue(fake_pe(debug=True))
    assert symbols.debug_residue(fake_pe(symtab=True)), "COFF 符號表也算殘留"


@pytest.mark.memory_only
def test_pe_debuglink_is_parsed() -> None:
    symbols = _symbols()
    assert symbols.pe_debuglink(fake_pe(debuglink=("serialwrapd.exe.debug", 0x1234ABCD))) == (
        "serialwrapd.exe.debug",
        0x1234ABCD,
    )
    # 檔名長度剛好是 4 的倍數減 1、是 4 的倍數：補齊位元組數不同，CRC 位置都要正確。
    for name in ("abc", "abcd", "a.exe.debug", "ab.exe.debug"):
        assert symbols.pe_debuglink(fake_pe(debuglink=(name, 7))) == (name, 7)
    assert symbols.pe_debuglink(fake_pe()) is None
    assert symbols.debug_residue(fake_pe(debuglink=("x.exe.debug", 1))) == [], ".gnu_debuglink 不是除錯殘留"


def _pair(tmp_path: Path, platform: str) -> tuple[dict[str, bytes], dict[str, bytes]]:
    version_root = tmp_path / "v"
    symbols_dir = tmp_path / "s"
    if platform == "linux":
        write_linux_pair(version_root, symbols_dir, LINUX_BINARIES, VERSION)
    else:
        write_windows_pair(version_root, symbols_dir, WINDOWS_BINARIES, VERSION)
    binaries = {f"bin/{path.name}": path.read_bytes() for path in (version_root / "bin").iterdir()}
    files = {path.name: path.read_bytes() for path in symbols_dir.iterdir()}
    return binaries, files


@pytest.mark.memory_only
@pytest.mark.parametrize("platform", ["linux", "windows"])
def test_matching_symbols_are_accepted(tmp_path: Path, platform: str) -> None:
    binaries, files = _pair(tmp_path, platform)
    _symbols().verify_pairing(platform=platform, version=VERSION, binaries=binaries, symbols=files)


def _mutations(platform: str):
    other_id = build_id_for("other")
    name = LINUX_BINARIES[1] if platform == "linux" else WINDOWS_BINARIES[1]

    def replace_binary(binaries, files, data):
        binaries[f"bin/{name}"] = data

    def rebuilt_binary(binaries, files):
        # 重建後的執行檔：build-id／雜湊與符號檔不同。
        data = fake_elf(build_id=other_id, payload=b"rebuilt") if platform == "linux" else fake_pe(payload=b"rebuilt")
        replace_binary(binaries, files, data)

    def unstripped_binary(binaries, files):
        build_id = build_id_for(f"{VERSION}:{name}")
        data = fake_elf(build_id=build_id, debug=True) if platform == "linux" else fake_pe(debug=True)
        replace_binary(binaries, files, data)

    def missing_debug_file(binaries, files):
        del files[f"{name}.debug"]

    def extra_symbol_file(binaries, files):
        files[".mkbundle-owner"] = b"owner\n"

    def unlisted_binary(binaries, files):
        binaries["bin/extra-tool" + (".exe" if platform == "windows" else "")] = (
            fake_elf(build_id=other_id) if platform == "linux" else fake_pe(payload=b"extra")
        )

    def wrong_version(binaries, files):
        manifest = json.loads(files["SYMBOLS.json"])
        manifest["bundle_version"] = "0.0.1"
        files["SYMBOLS.json"] = json.dumps(manifest).encode()

    def tampered_debug(binaries, files):
        files[f"{name}.debug"] = files[f"{name}.debug"] + b"\0"

    cases = {
        "rebuilt_binary": rebuilt_binary,
        "unstripped_binary": unstripped_binary,
        "missing_debug_file": missing_debug_file,
        "extra_symbol_file": extra_symbol_file,
        "unlisted_binary": unlisted_binary,
        "wrong_version": wrong_version,
        "tampered_debug": tampered_debug,
    }
    if platform == "linux":
        def debug_build_id_mismatch(binaries, files):
            debug = fake_elf(build_id=other_id, debug=True)
            files[f"{name}.debug"] = debug
            manifest = json.loads(files["SYMBOLS.json"])
            for entry in manifest["files"]:
                if entry["debug_file"] == f"{name}.debug":
                    entry["debug_sha256"] = hashlib.sha256(debug).hexdigest()
            files["SYMBOLS.json"] = json.dumps(manifest).encode()

        def missing_build_id(binaries, files):
            data = fake_elf(build_id=None)
            binaries[f"bin/{name}"] = data
            manifest = json.loads(files["SYMBOLS.json"])
            for entry in manifest["files"]:
                if entry["binary"] == f"bin/{name}":
                    entry["binary_sha256"] = hashlib.sha256(data).hexdigest()
            files["SYMBOLS.json"] = json.dumps(manifest).encode()

        cases["debug_build_id_mismatch"] = debug_build_id_mismatch
        cases["missing_build_id"] = missing_build_id

        def pe_debug_file(binaries, files):
            # 跨平台的符號檔：Linux 執行檔配 PE 的 .debug（雜湊已同步更新，只剩格式不符）。
            _set_debug(files, name, fake_pe(debug=True, payload=b"windows"))

        cases["pe_debug_file"] = pe_debug_file
    else:
        debug_name = f"{name}.debug"

        def elf_debug_file(binaries, files):
            # 跨平台的符號檔：Windows 執行檔配 ELF 的 .debug，連 .gnu_debuglink 的 CRC 都配好，只剩格式不符。
            debug = fake_elf(build_id=other_id, debug=True)
            _set_debug(files, name, debug)
            _set_binary(binaries, files, name, fake_pe(payload=name.encode(), debuglink=(debug_name, zlib.crc32(debug))))

        def elf_binary(binaries, files):
            # 執行檔不是 PE（剝除乾淨的 ELF）；雜湊已同步更新。
            _set_binary(binaries, files, name, fake_elf(build_id=other_id))

        def missing_debuglink(binaries, files):
            # 剝除後沒有加 .gnu_debuglink：沒有內在配對，不能只憑 SYMBOLS.json 的雜湊放行。
            _set_binary(binaries, files, name, fake_pe(payload=name.encode()))

        def debuglink_wrong_crc(binaries, files):
            crc = zlib.crc32(files[debug_name]) ^ 1
            _set_binary(binaries, files, name, fake_pe(payload=name.encode(), debuglink=(debug_name, crc)))

        def debuglink_wrong_name(binaries, files):
            crc = zlib.crc32(files[debug_name])
            _set_binary(binaries, files, name, fake_pe(payload=name.encode(), debuglink=("serialwrap.exe.debug", crc)))

        def debug_from_another_build(binaries, files):
            # 另一次建置的同名 .debug：SYMBOLS.json 的雜湊同步改寫，只剩 .gnu_debuglink 的 CRC 不符。
            _set_debug(files, name, fake_pe(debug=True, payload=b"another build"))

        cases["elf_debug_file"] = elf_debug_file
        cases["elf_binary"] = elf_binary
        cases["missing_debuglink"] = missing_debuglink
        cases["debuglink_wrong_crc"] = debuglink_wrong_crc
        cases["debuglink_wrong_name"] = debuglink_wrong_name
        cases["debug_from_another_build"] = debug_from_another_build
    return cases


def _rewrite_entry(files, key: str, value: str, field: str, data: bytes) -> None:
    manifest = json.loads(files["SYMBOLS.json"])
    for entry in manifest["files"]:
        if entry[key] == value:
            entry[field] = hashlib.sha256(data).hexdigest()
    files["SYMBOLS.json"] = json.dumps(manifest).encode()


def _set_binary(binaries, files, name: str, data: bytes) -> None:
    binaries[f"bin/{name}"] = data
    _rewrite_entry(files, "binary", f"bin/{name}", "binary_sha256", data)


def _set_debug(files, name: str, data: bytes) -> None:
    files[f"{name}.debug"] = data
    _rewrite_entry(files, "debug_file", f"{name}.debug", "debug_sha256", data)


@pytest.mark.memory_only
@pytest.mark.parametrize(
    ("platform", "mutation"),
    [("linux", name) for name in sorted(_mutations("linux"))] + [("windows", name) for name in sorted(_mutations("windows"))],
)
def test_mismatched_symbols_are_rejected(tmp_path: Path, platform: str, mutation: str) -> None:
    binaries, files = _pair(tmp_path, platform)
    _mutations(platform)[mutation](binaries, files)
    with pytest.raises(_symbols().SymbolError):
        _symbols().verify_pairing(platform=platform, version=VERSION, binaries=binaries, symbols=files)


@pytest.mark.memory_only
@pytest.mark.parametrize("platform", ["linux", "windows"])
def test_regenerated_manifest_does_not_certify_mismatched_symbols(tmp_path: Path, platform: str) -> None:
    """mkbundle-windows.ps1 的 -PrebuiltBinDir 路徑會依複製進來的檔案重新寫 SYMBOLS.json。

    建置 A 的剝除後執行檔配上建置 B 的同名 .debug，再以正式的 write_manifest 重新產生 SYMBOLS.json：
    manifest 的雜湊必然與檔案一致，所以拒收必須來自執行檔本身的內在配對（Linux build-id、Windows .gnu_debuglink）。
    """
    symbols = _symbols()
    version_root = tmp_path / "v"
    symbols_dir = tmp_path / "s"
    if platform == "linux":
        write_linux_pair(version_root, symbols_dir, LINUX_BINARIES, VERSION)
        name = "serialwrapd"
        other = fake_elf(build_id=build_id_for("build B"), debug=True, payload=name.encode())
    else:
        write_windows_pair(version_root, symbols_dir, WINDOWS_BINARIES, VERSION)
        name = "serialwrapd.exe"
        other = fake_pe(debug=True, payload=b"build B")
    symbols.verify_dir(platform=platform, version=VERSION, bin_dir=version_root / "bin", symbols_dir=symbols_dir)
    (symbols_dir / f"{name}.debug").write_bytes(other)
    symbols.write_manifest(platform=platform, version=VERSION, bin_dir=version_root / "bin", symbols_dir=symbols_dir)
    with pytest.raises(symbols.SymbolError):
        symbols.verify_dir(platform=platform, version=VERSION, bin_dir=version_root / "bin", symbols_dir=symbols_dir)
    # 子命令同樣拒收（mkbundle-windows.ps1 呼叫的是 write-manifest 子命令）。
    rc = symbols.main([
        "write-manifest", "--platform", platform, "--version", VERSION,
        "--bin-dir", str(version_root / "bin"), "--symbols-dir", str(symbols_dir),
    ])
    assert rc != 0


@pytest.mark.memory_only
def test_mkbundle_windows_prebuilt_path_requires_the_debuglink() -> None:
    """-PrebuiltBinDir 的說明必須要求執行檔帶 .gnu_debuglink，且符號配對在 validate 與 zip 之前核對。"""
    text = MKBUNDLE_WINDOWS.read_text(encoding="utf-8-sig")
    doc = text[text.index(".PARAMETER PrebuiltBinDir"):text.index(".PARAMETER Com0comZip")]
    assert ".gnu_debuglink" in doc, "PrebuiltBinDir 說明必須寫明執行檔要以 .gnu_debuglink 指向同一次建置的 .debug"
    code = _code(text)
    manifest = code.index("'write-manifest'")
    validate = code.index("Invoke-Native $HostPython $validateArgs 'validate'")
    assert manifest < validate, "符號配對（write-manifest＋驗證）必須在 bundle validate／zip 之前，錯配不得先產出 zip"


# ---- 發布資產（release_assets）：tag、RC、補傳共用的名稱與驗證 ----


def _linux_tar(path: Path, version_root: Path, *, extra: dict[str, bytes] | None = None) -> None:
    prefix = f"serialwrap-{VERSION}-linux-x86_64"
    with tarfile.open(path, "w:gz") as tar:
        for file in sorted((version_root / "bin").iterdir()):
            tar.add(file, arcname=f"{prefix}/versions/{VERSION}/bin/{file.name}")
        for name, data in (extra or {}).items():
            info = tarfile.TarInfo(f"{prefix}/{name}")
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))


def _windows_zip(path: Path, version_root: Path, *, extra: dict[str, bytes] | None = None) -> None:
    prefix = f"serialwrap-{VERSION}-windows-x86_64"
    with zipfile.ZipFile(path, "w") as zipped:
        for file in sorted((version_root / "bin").iterdir()):
            zipped.write(file, f"{prefix}/versions/{VERSION}/bin/{file.name}")
            if file.name != "sw-com0com-helper.exe":
                zipped.write(file, f"{prefix}/bin/{file.name}")
        for name, data in (extra or {}).items():
            zipped.writestr(f"{prefix}/{name}", data)


def _symbol_archive(path: Path, symbols_dir: Path, platform: str) -> None:
    top = f"serialwrap-{VERSION}-{platform}-x86_64-debug"
    if platform == "linux":
        with tarfile.open(path, "w:gz") as tar:
            for file in sorted(symbols_dir.iterdir()):
                tar.add(file, arcname=f"{top}/{file.name}")
    else:
        with zipfile.ZipFile(path, "w") as zipped:
            for file in sorted(symbols_dir.iterdir()):
                zipped.write(file, f"{top}/{file.name}")


def _archives(tmp_path: Path, platform: str, *, bundle_extra: dict[str, bytes] | None = None) -> tuple[Path, Path]:
    version_root = tmp_path / "v"
    symbols_dir = tmp_path / "s"
    if platform == "linux":
        write_linux_pair(version_root, symbols_dir, LINUX_BINARIES, VERSION)
        bundle = tmp_path / f"serialwrap-{VERSION}-linux-x86_64.tar.gz"
        _linux_tar(bundle, version_root, extra=bundle_extra)
        symbols = tmp_path / f"serialwrap-{VERSION}-linux-x86_64-debug.tar.gz"
    else:
        write_windows_pair(version_root, symbols_dir, WINDOWS_BINARIES, VERSION)
        bundle = tmp_path / f"serialwrap-{VERSION}-windows-x86_64.zip"
        _windows_zip(bundle, version_root, extra=bundle_extra)
        symbols = tmp_path / f"serialwrap-{VERSION}-windows-x86_64-debug.zip"
    _symbol_archive(symbols, symbols_dir, platform)
    return bundle, symbols


@pytest.mark.memory_only
def test_symbol_asset_names_are_whitelisted() -> None:
    assets = _assets()
    assert assets.symbol_asset_name(VERSION, "linux") == f"serialwrap-{VERSION}-linux-x86_64-debug.tar.gz"
    assert assets.symbol_asset_name(VERSION, "windows") == f"serialwrap-{VERSION}-windows-x86_64-debug.zip"
    for kind, guide in (("rc", "RC-INSTALL.md"), ("release", "RELEASE-INSTALL.md")):
        assert assets.expected_asset_names(VERSION, kind) == {
            f"serialwrap-{VERSION}-linux-x86_64.tar.gz",
            f"serialwrap-{VERSION}-linux-x86_64.tar.xz",
            f"serialwrap-{VERSION}-windows-x86_64.zip",
            f"serialwrap-{VERSION}-linux-x86_64-debug.tar.gz",
            f"serialwrap-{VERSION}-windows-x86_64-debug.zip",
            f"serialwrap-share-{VERSION}.ps1",
            guide,
            "SHA256SUMS",
        }


@pytest.mark.memory_only
@pytest.mark.parametrize("platform", ["linux", "windows"])
def test_symbol_assets_verify_against_the_bundle_archive(tmp_path: Path, platform: str) -> None:
    bundle, symbols = _archives(tmp_path, platform)
    _assets().verify_symbol_assets(version=VERSION, platform=platform, bundle_archive=bundle, symbols_archive=symbols)


@pytest.mark.memory_only
@pytest.mark.parametrize("platform", ["linux", "windows"])
def test_bundle_archive_must_not_ship_symbol_files(tmp_path: Path, platform: str) -> None:
    bundle, symbols = _archives(tmp_path, platform, bundle_extra={f"versions/{VERSION}/bin/serialwrapd.debug": b"x"})
    with pytest.raises(_assets().ReleaseValidationError, match="符號"):
        _assets().verify_symbol_assets(version=VERSION, platform=platform, bundle_archive=bundle, symbols_archive=symbols)


@pytest.mark.process_rpc
def test_verify_symbols_cli_reports_mismatch(tmp_path: Path) -> None:
    bundle, symbols = _archives(tmp_path / "a", "linux")
    other_bundle, _ = _archives(tmp_path / "b", "windows")
    command = [sys.executable, str(ROOT / "scripts/rust/release_assets.py"), "verify-symbols", "--platform", "linux",
               "--version", VERSION, "--bundle", str(bundle), "--symbols", str(symbols)]
    ok = subprocess.run(command, capture_output=True, text=True, timeout=60, check=False)
    assert ok.returncode == 0, ok.stdout + ok.stderr
    bad = subprocess.run(command[:-4] + ["--bundle", str(other_bundle), "--symbols", str(symbols)],
                         capture_output=True, text=True, timeout=60, check=False)
    assert bad.returncode != 0


# ---- release.yml：tag、RC、補傳 ----


@pytest.mark.memory_only
def test_linux_tag_job_packages_verifies_and_uploads_symbols() -> None:
    mkbundle = _job_step("publish-linux-bundle", "mkbundle")["run"]
    assert '--symbols-out "$RUNNER_TEMP/symbols/serialwrap-${VERSION}-linux-x86_64-debug"' in mkbundle
    symbols = _job_step("publish-linux-bundle", "symbols")["run"]
    for needle in (
        'symbols_name="serialwrap-${VERSION}-linux-x86_64-debug"',
        "release_assets.py package-symbols --platform linux",
        '>> SHA256SUMS',
        "sha256sum -c SHA256SUMS",
        "release_assets.py verify-symbols --platform linux",
    ):
        assert needle in symbols, f"symbols 步驟缺少 {needle!r}"
    steps = [step.get("id") for step in _jobs()["publish-linux-bundle"]["steps"]]
    assert steps.index("package") < steps.index("symbols") < steps.index("upload")
    upload = _job_step("publish-linux-bundle", "upload")["run"]
    assert '"dist/serialwrap-${VERSION}-linux-x86_64-debug.tar.gz"' in upload


@pytest.mark.process_rpc
def test_windows_tag_and_backfill_job_packages_verifies_and_uploads_symbols(tmp_path: Path) -> None:
    job = "publish-windows-bundle"
    mkbundle = _job_step(job, "mkbundle")["run"]
    # 符號輸出與驗證的參數由 backfill-run 決定：workflow 傳入 -debug 路徑並執行 verify-symbols 命令。
    assert '--symbols-out "$out-debug"' in mkbundle and '--symbols-zip-path "$zipDir\\$name-debug.zip"' in mkbundle
    # 建包器拒絕把 zip 寫進原始碼樹；tag 路徑的 SOURCE_DIR 是 repo 根目錄，build 不得直接輸出到 dist\\。
    build_line = next(line for line in mkbundle.splitlines() if "backfill-run --kind build" in line)
    assert "dist\\" not in build_line and "$zipDir = Join-Path $env:RUNNER_TEMP" in mkbundle
    assert mkbundle.index("--kind build") < mkbundle.index("Copy-Item -Path (Join-Path $zipDir '*.zip')") < mkbundle.index("--kind imports")
    assert "backfill-run --kind verify-symbols" in mkbundle
    out = "/tmp/b/serialwrap-0.5.3-windows-x86_64"
    src = tmp_path / "src"
    (src / "packaging" / "com0com").mkdir(parents=True)
    (src / "packaging" / "third-party").mkdir(parents=True)
    (src / "contracts").mkdir(parents=True)
    (src / "VERSION").write_text("0.5.3\n", encoding="utf-8")
    (src / "packaging/com0com/PROVENANCE.json").write_text("{}", encoding="utf-8")
    (src / "contracts/release_manifest.schema.json").write_text("{}", encoding="utf-8")
    (src / "packaging/third-party/THIRD-PARTY-LICENSES-windows.txt").write_text("ok\n", encoding="utf-8")
    base = [sys.executable, str(ROOT / "scripts/rust/release_assets.py"), "backfill-argv", "--tag", "v0.5.3",
            "--source-root", str(src), "--repo-root", "."]
    built = subprocess.run(
        [*base, "--kind", "build", "--out", out, "--com0com-zip", "c.zip", "--zip-path", "z.zip",
         "--symbols-out", out + "-debug", "--symbols-zip-path", "zd.zip"],
        capture_output=True, text=True, check=True, timeout=30,
    ).stdout.splitlines()
    assert ["-SymbolsOut", out + "-debug", "-SymbolsZipPath", "zd.zip"] == built[-4:]
    verified = subprocess.run(
        [*base, "--kind", "verify-symbols", "--zip-path", "z.zip", "--symbols-zip-path", "zd.zip"],
        capture_output=True, text=True, check=True, timeout=30,
    ).stdout.splitlines()
    assert verified[2:4] == ["verify-symbols", "--platform"] and verified[4] == "windows"
    guard = _job_step(job, "refuse-dispatch-overwrite")["run"]
    assert 'symbols_name="serialwrap-${VERSION}-windows-x86_64-debug.zip"' in guard
    upload = _job_step(job, "upload")["run"]
    for needle in (
        'symbols_name="serialwrap-${VERSION}-windows-x86_64-debug.zip"',
        'sed -i "/  ${symbols_name}$/d"',
        '"dist/${symbols_name}"',
        '--pattern "${symbols_name}"',
    ):
        assert needle in upload, f"upload 步驟缺少 {needle!r}"
    # issue 414：免安裝分享的腳本釘住這份 zip，與它一起上傳、列入 SHA256SUMS 並重新下載核對。
    assert 'share_name="serialwrap-share-${VERSION}.ps1"' in guard and 'check_names+=("$symbols_name" "$share_name")' in guard
    for needle in (
        'share_name="serialwrap-share-${VERSION}.ps1"',
        'sed -i "/  ${share_name}$/d"',
        '"dist/${share_name}"',
        '--pattern "${share_name}"',
    ):
        assert needle in upload, f"upload 步驟缺少 {needle!r}"
    probe = _job_step(job, "mingw-probe")["run"]
    assert "objcopy" in probe, "MinGW 探測必須確認 objcopy（剝除與另存符號）"


@pytest.mark.memory_only
def test_rc_promotion_uploads_symbol_assets() -> None:
    create = next(
        step["run"] for step in _jobs()["promote-rc-assets"]["steps"] if step["name"].startswith("Create formal draft")
    )
    for platform, suffix in (("linux", "tar.gz"), ("windows", "zip")):
        assert f'"$formal_assets/serialwrap-${{VERSION}}-{platform}-x86_64-debug.{suffix}"' in create
    tool = (ROOT / "scripts" / "rust" / "publish_rc_assets.sh").read_text(encoding="utf-8")
    for needle in ("--linux-symbols", "--windows-symbols", "-debug.tar.gz", "-debug.zip"):
        assert needle in tool, f"publish_rc_assets.sh 缺少 {needle!r}"


@pytest.mark.memory_only
def test_backfill_and_rc_whitelists_use_the_same_asset_names() -> None:
    assets = _assets()
    version = "9.8.7"
    guard = _job_step("publish-windows-bundle", "refuse-dispatch-overwrite")["run"]
    upload = _job_step("publish-windows-bundle", "upload")["run"]
    rendered = (guard + upload).replace("${VERSION}", version)
    for platform in ("windows",):
        assert assets.symbol_asset_name(version, platform) in rendered
    linux_upload = _job_step("publish-linux-bundle", "upload")["run"].replace("${VERSION}", version)
    assert assets.symbol_asset_name(version, "linux") in linux_upload
    whitelist = assets.expected_asset_names(version, "release")
    uploaded = set(re.findall(r"serialwrap-9\.8\.7-[a-z0-9_.-]+", rendered + linux_upload))
    assert uploaded <= whitelist, f"補傳／tag 路徑上傳了白名單外的資產：{sorted(uploaded - whitelist)}"


# ---- RC 路徑：prepare-rc-assets／validate-assets／prepare-formal-assets ----


def _rc_assets(tmp_path: Path) -> Path:
    rc = importlib.import_module("test_release_rc_workflow")
    return rc._assets(tmp_path)


def _stage2_source(tmp_path: Path) -> Path:
    """Stage 2 假安裝包對應的來源樹（自帶 ``retired: false``），不隨 repo 目前的退役開關改變。"""
    return importlib.import_module("test_release_rc_workflow")._stage2_source(tmp_path)


def _rewrite_sums(assets: Path) -> None:
    names = sorted(path.name for path in assets.iterdir() if path.name != "SHA256SUMS")
    (assets / "SHA256SUMS").write_text(
        "".join(f"{hashlib.sha256((assets / name).read_bytes()).hexdigest()}  {name}\n" for name in names),
        encoding="ascii",
    )


@pytest.mark.memory_only
@pytest.mark.parametrize("platform", ["linux", "windows"])
def test_rc_assets_require_the_symbol_asset(tmp_path: Path, platform: str) -> None:
    assets = _rc_assets(tmp_path)
    (assets / _assets().symbol_asset_name(VERSION, platform)).unlink()
    _rewrite_sums(assets)
    with pytest.raises(_assets().ReleaseValidationError, match="debug"):
        _assets().validate_assets(
            tag=f"v{VERSION}-rc.1", version_file=_stage2_source(tmp_path), tag_commit="a" * 40, assets_dir=assets
        )


@pytest.mark.memory_only
@pytest.mark.parametrize("platform", ["linux", "windows"])
def test_rc_assets_reject_symbols_from_another_build(tmp_path: Path, platform: str) -> None:
    assets = _rc_assets(tmp_path / "a")
    other = _rc_assets(tmp_path / "b")
    name = _assets().symbol_asset_name(VERSION, platform)
    # 另一次建置（同版本）的符號檔：把其中一個執行檔換成不同內容後重新產生，雜湊與 build-id 都不同。
    rc = importlib.import_module("test_release_rc_workflow")
    bundle = rc._bundle(tmp_path / "c", platform)
    version_root = bundle / "versions" / VERSION
    symbols_dir = rc._symbols_dir(bundle)
    for path in symbols_dir.iterdir():
        path.unlink()
    if platform == "linux":
        write_linux_pair(version_root, symbols_dir, ("serialwrap", "serialwrapd-other"), VERSION)
    else:
        write_windows_pair(version_root, symbols_dir, ("serialwrap.exe", "serialwrapd-other.exe"), VERSION)
    (assets / name).unlink()
    _symbol_archive(assets / name, symbols_dir, platform)
    _rewrite_sums(assets)
    assert (other / name).is_file()
    with pytest.raises(_assets().ReleaseValidationError):
        _assets().validate_assets(
            tag=f"v{VERSION}-rc.1", version_file=_stage2_source(tmp_path), tag_commit="a" * 40, assets_dir=assets
        )


# ---------------------------------------------------------------- G2：Windows 路徑前置檢查與雙 zip 互異


MKBUNDLE_WINDOWS_PY = ROOT / "scripts" / "rust" / "mkbundle_windows.py"


def _snapshot_tree(root: Path) -> dict[str, bytes]:
    return {
        p.relative_to(root).as_posix(): p.read_bytes()
        for p in sorted(root.rglob("*"))
        if p.is_file()
    }


def _run_win_helper(*args: str, cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-I", "-B", str(MKBUNDLE_WINDOWS_PY), *args],
        cwd=cwd or ROOT,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )


@pytest.mark.memory_only
def test_g2_mkbundle_windows_checks_all_paths_before_any_delete_or_write() -> None:
    """G2：mkbundle-windows.ps1 必須在第一次 Remove-Item／New-Item／Set-Content 前呼叫 check-paths 完成全部路徑與所有權檢查。"""
    code = _code(MKBUNDLE_WINDOWS.read_text(encoding="utf-8-sig"))
    assert "'check-paths'" in code, "mkbundle-windows.ps1 必須呼叫 mkbundle_windows.py check-paths"
    check_pos = code.index("'check-paths'")
    for mutating in ("Remove-Item", "New-Item", "Set-Content"):
        first_mut = code.index(mutating)
        assert check_pos < first_mut, f"check-paths 必須在任何 {mutating} 之前執行（check={check_pos}, {mutating}={first_mut}）"
    for flag in ("'--out'", "'--symbols-out'", "'--source-root'", "'--zip-path'", "'--symbols-zip-path'"):
        assert flag in code, f"check-paths 呼叫缺少 {flag}"


@pytest.mark.process_rpc
def test_g2_check_paths_rejects_overlap_zip_collision_and_input_tree_preserving_files(tmp_path: Path) -> None:
    """G2(a)(b)(c)(d)：相等、包含、雙 zip 同路徑（含大小寫與 ./..）、輸出在輸入樹內與所有權不符皆拒絕，既有檔不變。"""
    source = tmp_path / "src"
    source.mkdir()
    (source / "VERSION").write_text("0.5.3\n", encoding="utf-8")

    out = tmp_path / "candidate"
    out.mkdir()
    (out / ".mkbundle-owner").write_text("mkbundle-windows.ps1\n", encoding="utf-8")
    (out / "keep.bin").write_bytes(b"existing-candidate-bytes")

    foreign_sym = tmp_path / "foreign-symbols"
    foreign_sym.mkdir()
    (foreign_sym / "user-data.txt").write_bytes(b"do-not-delete")

    prebuilt = tmp_path / "prebuilt"
    prebuilt.mkdir()
    (prebuilt / "serialwrap.exe").write_bytes(b"exe")

    before_out = _snapshot_tree(out)
    before_foreign = _snapshot_tree(foreign_sym)
    before_source = _snapshot_tree(source)

    # (a) SymbolsOut 等於 Out（含 . 路徑差異）
    for sym in (str(out), f"{out}/.", f"{out}/sub/.."):
        res = _run_win_helper("check-paths", "--out", str(out), "--symbols-out", sym, "--source-root", str(source))
        assert res.returncode == 1 and "SymbolsOut" in res.stderr, f"G2(a) SymbolsOut={sym} 必須以路徑檢查失敗：{res.stderr}"
    # (b) SymbolsOut 在 Out 之下，以及 Out 在 SymbolsOut 之下
    res_sub = _run_win_helper("check-paths", "--out", str(out), "--symbols-out", str(out / "debug"), "--source-root", str(source))
    assert res_sub.returncode == 1 and "SymbolsOut" in res_sub.stderr, res_sub.stderr
    res_parent = _run_win_helper("check-paths", "--out", str(out / "inner"), "--symbols-out", str(out), "--source-root", str(source))
    assert res_parent.returncode == 1 and "SymbolsOut" in res_parent.stderr, res_parent.stderr
    # 所有權：Out 有 marker 但 SymbolsOut 無 marker
    res_own = _run_win_helper("check-paths", "--out", str(out), "--symbols-out", str(foreign_sym), "--source-root", str(source))
    assert res_own.returncode == 1 and ".mkbundle-owner" in res_own.stderr, res_own.stderr

    # (c) 兩個 zip 解析為同一路徑（Windows 大小寫、.、..、正反斜線差異）
    good_sym = tmp_path / "candidate-debug"
    for z1, z2 in (
        (str(tmp_path / "dist" / "out.zip"), str(tmp_path / "dist" / "out.zip")),
        (str(tmp_path / "dist" / "Out.ZIP"), str(tmp_path / "dist" / "." / "sub" / ".." / "out.zip")),
        (r"C:\dist\Serialwrap.zip", r"c:/dist/./nested/../serialwrap.ZIP"),
    ):
        extra = ["--no-fs-check"] if z1.startswith("C:") else []
        res_zip = _run_win_helper(
            "check-paths", "--out", str(out), "--symbols-out", str(good_sym),
            "--source-root", str(source), "--zip-path", z1, "--symbols-zip-path", z2, *extra,
        )
        assert res_zip.returncode == 1 and "同一路徑" in res_zip.stderr, f"G2(c) ({z1!r}, {z2!r})：{res_zip.stderr}"

    # (d) 輸出在輸入樹內（Out、SymbolsOut、ZipPath、SymbolsZipPath 落在 SourceRoot 或 PrebuiltBinDir 內，或 Out 包含 SourceRoot）
    bad_in_tree_cases = [
        ("--out", str(source / "out"), "--symbols-out", str(good_sym)),
        ("--out", str(out), "--symbols-out", str(source / "sym")),
        ("--out", str(out), "--symbols-out", str(good_sym), "--zip-path", str(source / "a.zip")),
        ("--out", str(out), "--symbols-out", str(good_sym), "--symbols-zip-path", str(source / "b.zip")),
        ("--out", str(prebuilt / "out"), "--symbols-out", str(good_sym), "--prebuilt-bin-dir", str(prebuilt)),
        ("--out", str(tmp_path), "--symbols-out", str(good_sym)),
        ("--out", str(out), "--symbols-out", str(good_sym), "--zip-path", str(out / "inside.zip")),
        ("--out", str(out), "--symbols-out", str(good_sym), "--symbols-zip-path", str(good_sym / "inside.zip")),
    ]
    for case_args in bad_in_tree_cases:
        res_in = _run_win_helper("check-paths", "--source-root", str(source), *case_args)
        assert res_in.returncode == 1, f"G2(d) {case_args} 必須拒絕：{res_in.stderr}"

    # 所有被拒絕的呼叫後，既有目錄檔案內容原封不動
    assert _snapshot_tree(out) == before_out
    assert _snapshot_tree(foreign_sym) == before_foreign
    assert _snapshot_tree(source) == before_source

    # 正向對照：合法互異路徑應通過
    ok = _run_win_helper(
        "check-paths", "--out", str(out), "--symbols-out", str(good_sym), "--source-root", str(source),
        "--prebuilt-bin-dir", str(prebuilt),
        "--zip-path", str(tmp_path / "dist" / "bundle.zip"),
        "--symbols-zip-path", str(tmp_path / "dist" / "bundle-debug.zip"),
    )
    assert ok.returncode == 0, ok.stdout + ok.stderr


@pytest.mark.process_rpc
def test_g2_cmd_zip_refuses_overwrite_and_output_inside_input_tree(tmp_path: Path) -> None:
    """G2(c)(d)／FR-proto-08：cmd_zip 拒絕覆寫既有 zip、拒絕輸出位於輸入樹內，失敗時保留既有檔案內容。"""
    bundle = tmp_path / "serialwrap-0.5.3-windows-x86_64"
    bundle.mkdir()
    (bundle / "hello.txt").write_bytes(b"bundle-content")
    symbols = tmp_path / "serialwrap-0.5.3-windows-x86_64-debug"
    symbols.mkdir()
    (symbols / "example.exe.debug").write_bytes(b"debug-content")

    # 1. 同路徑呼叫兩次：第一次交付安裝包，第二次必須拒絕覆寫且保留安裝包內容
    target_zip = tmp_path / "dist" / "same.zip"
    first = _run_win_helper("zip", "--bundle-root", str(bundle), "--output", str(target_zip))
    assert first.returncode == 0, first.stdout + first.stderr
    first_bytes = target_zip.read_bytes()
    second = _run_win_helper("zip", "--bundle-root", str(symbols), "--output", str(target_zip))
    assert second.returncode != 0, "第二次寫同一 zip 路徑必須拒絕覆寫"
    assert target_zip.read_bytes() == first_bytes, "拒絕覆寫時不得改動或刪除既有 zip"
    assert sorted(p.name for p in target_zip.parent.iterdir()) == ["same.zip"]

    # 2. 輸出位於輸入樹內：拒絕且保留既有檔
    inside_zip = bundle / "nested.zip"
    inside_zip.write_bytes(b"keep-inside")
    res_inside = _run_win_helper("zip", "--bundle-root", str(bundle), "--output", str(inside_zip))
    assert res_inside.returncode != 0, "輸出 zip 位於 bundle_root 內必須拒絕"
    assert inside_zip.is_file() and inside_zip.read_bytes() == b"keep-inside"


# ---------------------------------------------------------------- G7：同一 Release 所有壓縮檔（含符號檔）可重現且共用實作


def _set_created_at_and_metadata(
    bundle_dir: Path,
    symbols_dir: Path,
    *,
    created_at: str,
    mtime: int,
    file_mode: int,
    dir_mode: int,
) -> None:
    manifest_path = bundle_dir / "versions" / VERSION / "release-manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["created_at"] = created_at
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    for root in (bundle_dir, symbols_dir):
        for path in [root, *sorted(root.rglob("*"))]:
            if path.is_symlink():
                continue
            if path.is_dir():
                os.chmod(path, dir_mode)
            else:
                # 保留使用者可執行位元給原本可執行的檔案，其餘只改變 group/other 權限模擬不同 umask。
                cur = path.stat().st_mode
                mode = (file_mode | 0o100) if (cur & 0o100) else file_mode
                os.chmod(path, mode)
            os.utime(path, (mtime, mtime))


@pytest.mark.memory_only
def test_g7_symbol_and_bundle_archives_reproducible_across_mtime_and_umask(tmp_path: Path) -> None:
    """G7：只改來源 mtime、只改 umask（0022 vs 0077），Linux 與 Windows 符號檔與安裝包皆逐位元組相同且 header 固定。"""
    rc = importlib.import_module("test_release_rc_workflow")
    assets_mod = _assets()
    created_at = "2026-12-20T01:02:04Z"
    expected_epoch = 1797728524

    def build_rc(tag_dir: Path, *, mtime: int, file_mode: int, dir_mode: int) -> Path:
        linux = rc._bundle(tag_dir / "in", "linux")
        windows = rc._bundle(tag_dir / "in", "windows")
        linux_sym = rc._symbols_dir(linux)
        windows_sym = rc._symbols_dir(windows)
        (linux_sym / ".mkbundle-owner").write_text("owner\n", encoding="utf-8")
        (windows_sym / ".mkbundle-owner").write_text("owner\n", encoding="utf-8")
        _set_created_at_and_metadata(linux, linux_sym, created_at=created_at, mtime=mtime, file_mode=file_mode, dir_mode=dir_mode)
        _set_created_at_and_metadata(windows, windows_sym, created_at=created_at, mtime=mtime, file_mode=file_mode, dir_mode=dir_mode)
        guide = tag_dir / "guide.md"
        guide.write_text("試裝說明\n", encoding="utf-8")
        out = tag_dir / "out"
        assets_mod.prepare_rc_assets(
            tag=f"v{VERSION}-rc.1",
            version_file=_stage2_source(tmp_path),
            tag_commit=rc.COMMIT,
            linux_bundle=linux,
            windows_bundle=windows,
            linux_symbols=linux_sym,
            windows_symbols=windows_sym,
            guide=guide,
            out_dir=out,
        )
        return out

    base = build_rc(tmp_path / "base", mtime=1_700_000_000, file_mode=0o644, dir_mode=0o755)
    diff_mtime = build_rc(tmp_path / "diff-mtime", mtime=1_800_000_000, file_mode=0o644, dir_mode=0o755)
    diff_umask = build_rc(tmp_path / "diff-umask", mtime=1_700_000_000, file_mode=0o600, dir_mode=0o700)

    linux_dbg_name = assets_mod.symbol_asset_name(VERSION, "linux")
    win_dbg_name = assets_mod.symbol_asset_name(VERSION, "windows")
    win_bundle_name = f"serialwrap-{VERSION}-windows-x86_64.zip"

    for label, other in (("只改 mtime", diff_mtime), ("只改 umask", diff_umask)):
        assert (base / linux_dbg_name).read_bytes() == (other / linux_dbg_name).read_bytes(), f"{label}：Linux 符號檔不一致"
        assert (base / win_dbg_name).read_bytes() == (other / win_dbg_name).read_bytes(), f"{label}：Windows 符號檔不一致"
        assert (base / win_bundle_name).read_bytes() == (other / win_bundle_name).read_bytes(), f"{label}：Windows 安裝包不一致"
        assert (base / "SHA256SUMS").read_bytes() == (other / "SHA256SUMS").read_bytes(), f"{label}：SHA256SUMS 不一致"

    # 驗證 Linux 符號檔 gzip header（無檔名、mtime=0、level=9）與 tar 欄位正規化。
    linux_dbg_bytes = (base / linux_dbg_name).read_bytes()
    assert linux_dbg_bytes[:10] == bytes.fromhex("1f8b08000000000002ff"), f"gzip header 未固定：{linux_dbg_bytes[:10].hex()}"
    with tarfile.open(base / linux_dbg_name, mode="r:gz") as tar:
        members = tar.getmembers()
    assert {(m.uid, m.gid, m.uname, m.gname) for m in members} == {(0, 0, "", "")}
    assert {m.mtime for m in members} == {expected_epoch}
    assert all(m.mode == (0o755 if m.isdir() else 0o644) for m in members)
    assert not any(m.name.endswith(".mkbundle-owner") for m in members)

    # 驗證 Windows 符號檔 zip 欄位（時間取 bundle manifest epoch、權限固定 0644）。
    with zipfile.ZipFile(base / win_dbg_name) as zf:
        infos = zf.infolist()
    assert {info.date_time for info in infos} == {(2026, 12, 20, 1, 2, 4)}
    assert {info.external_attr for info in infos} == {0o100644 << 16}


@pytest.mark.process_rpc
def test_g7_tag_path_and_mkbundle_windows_share_reproducible_archiver(tmp_path: Path) -> None:
    """G7：tag 路徑的 Linux 符號打包與 Windows mkbundle_windows.py zip 與 RC 路徑共用同一可重現實作。"""
    symbols_step = _job_step("publish-linux-bundle", "symbols")["run"]
    assert "release_assets.py package-symbols --platform linux" in symbols_step
    assert "tar -C" not in symbols_step and "-czf" not in symbols_step

    rc = importlib.import_module("test_release_rc_workflow")
    assets_mod = _assets()
    created_at = "2026-12-20T01:02:04Z"

    linux = rc._bundle(tmp_path / "in", "linux")
    windows = rc._bundle(tmp_path / "in", "windows")
    linux_sym = rc._symbols_dir(linux)
    windows_sym = rc._symbols_dir(windows)
    (linux_sym / ".mkbundle-owner").write_text("owner\n", encoding="utf-8")
    (windows_sym / ".mkbundle-owner").write_text("owner\n", encoding="utf-8")
    _set_created_at_and_metadata(linux, linux_sym, created_at=created_at, mtime=1_700_000_000, file_mode=0o600, dir_mode=0o700)
    _set_created_at_and_metadata(windows, windows_sym, created_at=created_at, mtime=1_700_000_000, file_mode=0o600, dir_mode=0o700)

    guide = tmp_path / "guide.md"
    guide.write_text("試裝說明\n", encoding="utf-8")
    rc_out = tmp_path / "rc-out"
    assets_mod.prepare_rc_assets(
        tag=f"v{VERSION}-rc.1",
        version_file=_stage2_source(tmp_path),
        tag_commit=rc.COMMIT,
        linux_bundle=linux,
        windows_bundle=windows,
        linux_symbols=linux_sym,
        windows_symbols=windows_sym,
        guide=guide,
        out_dir=rc_out,
    )

    tag_out = tmp_path / "tag-out"
    res = subprocess.run(
        [
            sys.executable, str(ROOT / "scripts/rust/release_assets.py"), "package-symbols",
            "--platform", "linux", "--version", VERSION,
            "--symbols", str(linux_sym), "--bundle", str(linux), "--out-dir", str(tag_out),
        ],
        capture_output=True, text=True, timeout=30, check=False,
    )
    assert res.returncode == 0, res.stdout + res.stderr
    linux_dbg_name = assets_mod.symbol_asset_name(VERSION, "linux")
    assert (tag_out / linux_dbg_name).read_bytes() == (rc_out / linux_dbg_name).read_bytes()

    # Windows mkbundle_windows.py zip（含 --epoch-from）與 RC 路徑逐位元組相同。
    win_zip = tmp_path / "win-out" / f"serialwrap-{VERSION}-windows-x86_64.zip"
    win_sym_zip = tmp_path / "win-out" / f"serialwrap-{VERSION}-windows-x86_64-debug.zip"
    r1 = _run_win_helper("zip", "--bundle-root", str(windows), "--output", str(win_zip))
    assert r1.returncode == 0, r1.stdout + r1.stderr
    r2 = _run_win_helper("zip", "--bundle-root", str(windows_sym), "--epoch-from", str(windows), "--output", str(win_sym_zip))
    assert r2.returncode == 0, r2.stdout + r2.stderr
    assert win_zip.read_bytes() == (rc_out / win_zip.name).read_bytes()
    assert win_sym_zip.read_bytes() == (rc_out / win_sym_zip.name).read_bytes()


@pytest.mark.process_rpc
def test_g2_check_paths_rejects_file_outputs_that_are_ancestors_or_have_file_parents(tmp_path: Path) -> None:
    """G2（第 2 輪）：兩個 zip 互為祖先、或輸出的既有祖先是一般檔，必須在清理前拒絕，既有候選包不變。"""
    source = tmp_path / "src"
    source.mkdir()
    out = tmp_path / "candidate"
    out.mkdir()
    (out / ".mkbundle-owner").write_text("mkbundle-windows.ps1\n", encoding="utf-8")
    (out / "keep.bin").write_bytes(b"existing-candidate-bytes")
    good_sym = tmp_path / "candidate-debug"
    dist = tmp_path / "dist"
    plain = tmp_path / "plain-file"
    plain.write_bytes(b"i-am-a-file")
    before_out = _snapshot_tree(out)

    base = ("--out", str(out), "--symbols-out", str(good_sym), "--source-root", str(source))
    cases = {
        "zip 為 symbols zip 的祖先": ("--zip-path", str(dist / "a.zip"), "--symbols-zip-path", str(dist / "a.zip" / "debug.zip")),
        "symbols zip 為 zip 的祖先": ("--zip-path", str(dist / "b.zip" / "x.zip"), "--symbols-zip-path", str(dist / "b.zip")),
        "zip 的父路徑是一般檔": ("--zip-path", str(plain / "x.zip"), "--symbols-zip-path", str(dist / "ok.zip")),
        "symbols zip 的祖先是一般檔": ("--zip-path", str(dist / "ok2.zip"), "--symbols-zip-path", str(plain / "deep" / "y.zip")),
    }
    for label, extra in cases.items():
        res = _run_win_helper("check-paths", *base, *extra)
        assert res.returncode == 1, f"{label} 必須拒絕：{res.stdout}{res.stderr}"
    assert _snapshot_tree(out) == before_out
    assert plain.read_bytes() == b"i-am-a-file"


@pytest.mark.memory_only
def test_windows_bundle_python_helpers_print_utf8_regardless_of_console_encoding() -> None:
    """hosted Windows 的主控台編碼是 cp1252：建包流程呼叫、會把中文印到 stdout 的腳本必須自行改用 UTF-8。"""
    scripts = ROOT / "scripts" / "rust"
    builder = (scripts / "mkbundle-windows.ps1").read_text(encoding="utf-8-sig")
    names = sorted(set(re.findall(r"[a-z0-9_]+\.py", builder)))
    assert "check_link_profile.py" in names and "mkbundle_windows.py" in names
    missing = []
    for name in names:
        path = scripts / name
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        prints = [line for line in text.splitlines() if re.search(r"\bprint\(", line) and "sys.stderr" not in line]
        if any(not line.isascii() for line in prints) and "reconfigure" not in text:
            missing.append(name)
    assert not missing, f"會在 cp1252 主控台中斷：{missing}"
