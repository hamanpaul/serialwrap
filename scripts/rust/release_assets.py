#!/usr/bin/env python3
"""驗證並封裝 RC／正式版 release assets（含 v053 起獨立發布的符號資產）；Stage 2 或退役後的 Stage 3 由退役 metadata 決定。"""
from __future__ import annotations

import argparse
import dataclasses
import datetime
import errno
import gzip
import hashlib
import json
import lzma
import os
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path, PurePosixPath
from typing import Any, Iterable, Mapping, Sequence

_SCRIPT_DIR = str(Path(__file__).resolve().parent)
if _SCRIPT_DIR not in sys.path:
    sys.path.insert(0, _SCRIPT_DIR)

from com0com_digest import digest_records  # noqa: E402
from extract_com0com import REQUIRED_FILES as COM0COM_REQUIRED_FILES  # noqa: E402
import release_symbols  # noqa: E402
import share_bootstrap  # noqa: E402

TAG_RE = re.compile(r"^v(?P<version>[0-9]+\.[0-9]+\.[0-9]+)(?:-rc\.(?P<rc>[1-9][0-9]*))?$")
VERSION_RE = re.compile(r"^(?P<major>[0-9]+)\.(?P<minor>[0-9]+)\.(?P<patch>[0-9]+)$")
SHA256_ROW_RE = re.compile(r"^(?P<sha>[0-9a-f]{64})  (?P<name>[A-Za-z0-9][A-Za-z0-9._-]*)$")
BUNDLE_PLATFORMS = ("linux", "windows")
# v053 定案第 5 點（G3）：0.5.3 起正式版一律經由可驗證同版 RC 升級，找不到 RC 時不得走舊流程。
RC_REQUIRED_MIN_VERSION = (0, 5, 3)
# 逐版明列的例外：該版沒有 RC、由 tag 觸發的流程自行建置與測試。前提是整組資產驗證完才公開（finalize-release）。
# 不得改成範圍或萬用條件；只要該版出現過任何 RC（含草稿），例外就失效，必須走 RC 路徑。
NO_RC_WAIVERS = {
    "0.5.3": "2026-12-28 決定不做 RC：以同一份原始碼的本機正式包完成升級回滾、TestPilot、Windows 原生與實板檢查",
    "0.5.4": "2026-12-29 擁有者決定不做 RC：只含兩項小修正與容器長跑工具，各自的 PR 已通過完整 CI；0.5.3 長跑無新問題才發布",
    "1.0.0": "2026-12-31 擁有者決定不做 RC：除一行 Windows doctor 修正外，產品程式碼與 Linux 兩塊實板 A/B 測過的相同；建好停在草稿，以同一份檔案完成檢查後才公開",
}
# G4／G5：Windows bundle 補傳最舊支援 v0.5.0；0.5.1 起含 com0com；0.5.3 起納入 Linux tar.xz 與雙平台 debug 符號資產。
MIN_BACKFILL_VERSION = (0, 5, 0)
COM0COM_BACKFILL_MIN_VERSION = (0, 5, 1)
V053_ASSET_FORMAT_MIN_VERSION = (0, 5, 3)
# Python daemon 退役 metadata：`retired` 是發布 Stage 2 或 Stage 3（退役形狀）的唯一開關。
RETIREMENT_METADATA_REL = "packaging/python_daemon_retirement.json"
# v0.5.0 的來源樹還沒有這個檔；1.0.0 起缺檔視為錯誤，不當成未退役。
RETIREMENT_METADATA_REQUIRED_VERSION = (1, 0, 0)
# 可發布的建包 stage 與 release-manifest.json 的 stage 標籤。
RELEASE_STAGE_LABELS = {"2": "rust-2", "3": "3"}
# v053 E3 P4：Linux 安裝包同時發布 xz（體積小）與 gzip（0.5.2 以前的 install.sh 只認 gzip），兩者逐檔相同。
LINUX_XZ_SUFFIX = ".tar.xz"
XZ_PRESET = 9 | lzma.PRESET_EXTREME


class ReleaseValidationError(ValueError):
    """release tag 或資產不符合發布條件。"""


@dataclasses.dataclass(frozen=True)
class ReleaseTag:
    tag: str
    version: str
    kind: str
    rc_number: int | None = None


def parse_tag(tag: str) -> ReleaseTag:
    match = TAG_RE.fullmatch(tag)
    if match is None:
        raise ReleaseValidationError(f"release tag 格式不合法：{tag!r}；僅接受 v<VERSION> 或 v<VERSION>-rc.N")
    rc_text = match.group("rc")
    return ReleaseTag(
        tag=tag,
        version=match.group("version"),
        kind="rc" if rc_text is not None else "release",
        rc_number=int(rc_text) if rc_text is not None else None,
    )


def parse_version_tuple(version: str) -> tuple[int, int, int]:
    match = VERSION_RE.fullmatch(version)
    if match is None:
        raise ReleaseValidationError(f"版本格式不合法：{version!r}")
    return int(match.group("major")), int(match.group("minor")), int(match.group("patch"))


def allows_legacy_no_rc_fallback(version: str) -> bool:
    """0.5.2 以前允許無 RC 時退回舊流程；0.5.3 起要求可驗證的同版 RC，除非該版明列於 `NO_RC_WAIVERS`。"""
    return parse_version_tuple(version) < RC_REQUIRED_MIN_VERSION or version in NO_RC_WAIVERS


def check_legacy_fallback(
    tag: str, version_file: Path, releases: Sequence[Mapping[str, Any]] = (), git_tags: Sequence[str] = (),
) -> ReleaseTag:
    """核對正式 tag 是否允許在沒有 RC 時進入舊流程；0.5.3 起拒絕，明列例外的版本也不得有任何同版 RC。"""
    parsed = check_tag_version(tag, version_file)
    if parsed.kind != "release":
        raise ReleaseValidationError(f"只有正式版 tag 才能檢查舊流程回退：{tag}")
    if not allows_legacy_no_rc_fallback(parsed.version):
        raise ReleaseValidationError(
            f"{parsed.tag} 為 0.5.3 起正式版，找不到可驗證的同版 RC 時禁止退回舊流程"
        )
    if parsed.version in NO_RC_WAIVERS:
        # 唯讀 token 的 gh release list 看不到草稿，因此同時核對 git tag。
        names = {str(item.get("tagName")) for item in releases} | {name.strip() for name in git_tags}
        existing = sorted(name for name in names if name.startswith(f"{parsed.tag}-rc."))
        if existing:
            raise ReleaseValidationError(f"{parsed.tag} 已有同版 RC（含草稿），不適用無 RC 例外：{existing}")
    return parsed


def backfill_required_assets(version: str, *, sums_rows: Iterable[str] = ()) -> dict[str, list[str]]:
    """依版本回傳 Windows 補傳時必要的 Linux 與 Windows 資產清單（G4／G5）。

    ``sums_rows`` 為既有 SHA256SUMS 宣告的資產名稱：0.5.2 以前的版本最小集合不含 Linux xz，
    但既有清單若已宣告該版 xz，就必須同樣存在並核對雜湊，不得因版本規則較寬而略過。
    """
    parsed = parse_version_tuple(version)
    if parsed < MIN_BACKFILL_VERSION:
        raise ReleaseValidationError(
            f"不支援補傳低於 v0.5.0 的版本：v{version}（最舊可補傳的版本為 v0.5.0）"
        )
    linux = [_bundle_asset_name(version, "linux")]
    windows = [_bundle_asset_name(version, "windows")]
    if parsed >= V053_ASSET_FORMAT_MIN_VERSION:
        linux.append(linux_xz_asset_name(version))
        linux.append(symbol_asset_name(version, "linux"))
        windows.append(symbol_asset_name(version, "windows"))
        windows.append(share_bootstrap.asset_name(version))
    elif linux_xz_asset_name(version) in set(sums_rows):
        linux.append(linux_xz_asset_name(version))
    return {"linux": linux, "windows": windows}


def resolve_backfill_plan(*, tag: str, source_root: Path) -> dict[str, Any]:
    """依目標 tag 與來源樹決定 Windows 補傳的版本規則；不支援或缺少該版必要檔時於開頭拒絕（G5）。"""
    parsed = parse_tag(tag)
    if parsed.kind != "release":
        raise ReleaseValidationError(f"Windows 補傳只接受正式版 tag：{tag}")
    min_ver_text = ".".join(str(part) for part in MIN_BACKFILL_VERSION)
    ver_tuple = parse_version_tuple(parsed.version)
    if ver_tuple < MIN_BACKFILL_VERSION:
        raise ReleaseValidationError(
            f"不支援補傳 {tag}；最舊可補傳的版本為 v{min_ver_text}"
        )
    if source_root.is_symlink() or not source_root.is_dir():
        raise ReleaseValidationError(f"補傳來源目錄不存在或不是一般目錄：{source_root}")
    source_version = read_version_file(source_root / "VERSION")
    if source_version != parsed.version:
        raise ReleaseValidationError(
            f"來源樹 VERSION ({source_version}) 與目標 tag {tag} 不符"
        )

    has_v053 = ver_tuple >= V053_ASSET_FORMAT_MIN_VERSION
    has_com0com = ver_tuple >= COM0COM_BACKFILL_MIN_VERSION
    use_source_scripts = not has_v053
    stage = release_bundle_plan(source_root)["stage"]
    profile = (
        f"v053-stage{stage}"
        if has_v053
        else ("legacy-stage2-com0com" if has_com0com else "legacy-stage2-no-com0com")
    )

    required_files = ["contracts/release_manifest.schema.json"]
    if use_source_scripts:
        required_files.extend([
            "scripts/rust/mkbundle-windows.ps1",
            "scripts/rust/mkbundle_windows.py",
            "scripts/rust/smoke-windows-bundle.ps1",
            "scripts/rust/check_win_imports.py",
            "scripts/rust/check_test_hook_markers.py",
            "scripts/rust/win-python-3.12.3.sha256",
            "scripts/rust/win-bundle-requirements.txt",
        ])
    if has_com0com:
        required_files.append("packaging/com0com/PROVENANCE.json")
        if use_source_scripts:
            required_files.extend([
                "scripts/rust/extract_com0com.py",
                "scripts/rust/com0com_digest.py",
            ])
    if has_v053:
        required_files.append("packaging/third-party/THIRD-PARTY-LICENSES-windows.txt")

    missing = [rel for rel in required_files if not (source_root / rel).is_file()]
    if missing:
        raise ReleaseValidationError(
            f"{tag} 來源樹缺少該版補傳必要檔案（最舊可補傳的版本為 v{min_ver_text}）：{missing}"
        )

    if use_source_scripts and has_com0com:
        builder_text = (source_root / "scripts/rust/mkbundle-windows.ps1").read_text(encoding="utf-8-sig")
        if "[string]$Com0comZip" not in builder_text:
            raise ReleaseValidationError(
                f"{tag} 來源樹的 mkbundle-windows.ps1 未支援 -Com0comZip（最舊可補傳的版本為 v{min_ver_text}）"
            )

    assets = backfill_required_assets(parsed.version)
    return {
        "tag": parsed.tag,
        "version": parsed.version,
        "min_backfill_version": min_ver_text,
        "profile": profile,
        "bundle_stage": stage,
        "use_source_scripts": use_source_scripts,
        "has_com0com": has_com0com,
        "has_symbols": has_v053,
        "has_linux_xz": has_v053,
        "requires_v053_checks": has_v053,
        "required_linux_assets": assets["linux"],
        "windows_assets": assets["windows"],
    }


def check_windows_backfill_prereqs(
    *, version: str, sums_path: Path, release_asset_names: Iterable[str],
) -> list[str]:
    """Windows 補傳上傳前：依版本確認所有必要 Linux 資產同時存在於 Release 與 SHA256SUMS（G4）。"""
    sums = _parse_sums(sums_path)
    required_linux = backfill_required_assets(version, sums_rows=sums)["linux"]
    present = {name.strip() for name in release_asset_names if name.strip()}
    missing_release = [name for name in ("SHA256SUMS", *required_linux) if name not in present]
    if missing_release:
        raise ReleaseValidationError(
            f"v{version} Release 缺少必要既有資產，拒絕上傳 Windows 資產：{missing_release}"
        )
    missing_sums = [name for name in required_linux if name not in sums]
    if missing_sums:
        raise ReleaseValidationError(
            f"v{version} SHA256SUMS 缺少必要 Linux 資產列，拒絕上傳 Windows 資產：{missing_sums}"
        )
    return required_linux


def verify_windows_backfill_downloads(*, version: str, download_dir: Path) -> list[str]:
    """Windows 補傳上傳後：逐一確認該版本所有必要資產皆已下載且與 SHA256SUMS 相符（不用 --ignore-missing，G4）。"""
    if download_dir.is_symlink() or not download_dir.is_dir():
        raise ReleaseValidationError(f"驗證下載目錄不存在或不是一般目錄：{download_dir}")
    sums = _parse_sums(download_dir / "SHA256SUMS")
    spec = backfill_required_assets(version, sums_rows=sums)
    required = [*spec["linux"], *spec["windows"]]
    missing_rows = [name for name in required if name not in sums]
    if missing_rows:
        raise ReleaseValidationError(f"v{version} SHA256SUMS 缺少必要資產列：{missing_rows}")
    for name in required:
        path = download_dir / name
        if path.is_symlink() or not path.is_file():
            raise ReleaseValidationError(f"v{version} 上傳後下載缺少必要資產：{name}")
        actual_sha = sha256_file(path)
        if actual_sha != sums[name]:
            raise ReleaseValidationError(
                f"v{version} 資產雜湊不符：{name} expected={sums[name]} actual={actual_sha}"
            )
    # 下載目錄內若有其他列在 SHA256SUMS 的檔案，一併核對雜湊。
    for name, expected_sha in sorted(sums.items()):
        if name in required:
            continue
        path = download_dir / name
        if path.is_file() and not path.is_symlink():
            actual_sha = sha256_file(path)
            if actual_sha != expected_sha:
                raise ReleaseValidationError(
                    f"v{version} 既有資產雜湊不符：{name} expected={expected_sha} actual={actual_sha}"
                )
    return required


def read_version_file(path: Path) -> str:
    try:
        version = path.read_text(encoding="utf-8").strip()
    except OSError as exc:
        raise ReleaseValidationError(f"無法讀取 VERSION：{exc}") from exc
    if re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version) is None:
        raise ReleaseValidationError(f"VERSION 格式不合法：{version!r}")
    return version


def check_tag_version(tag: str, version_file: Path) -> ReleaseTag:
    parsed = parse_tag(tag)
    expected = read_version_file(version_file)
    if parsed.version != expected:
        raise ReleaseValidationError(f"tag {tag} 的版本 {parsed.version} 與 VERSION {expected} 不符")
    return parsed


def _retirement_module() -> Any:
    """載入 bundle_plan 規則表。

    延後匯入：只有需要判斷 stage 的命令用到它，單獨打包或驗證符號時不需要 `tools/`。
    """
    repo_root = str(Path(__file__).resolve().parents[2])
    if repo_root not in sys.path:
        sys.path.insert(0, repo_root)
    from tools.stage3 import retirement

    return retirement


def _load_retirement(source_root: Path) -> dict[str, Any]:
    """讀取被建置或驗證的那棵來源樹的退役 metadata（補傳舊 tag 時不是觸發 ref 的那一份）。"""
    path = source_root / RETIREMENT_METADATA_REL
    if not path.exists() and not path.is_symlink():
        version = read_version_file(source_root / "VERSION")
        if parse_version_tuple(version) >= RETIREMENT_METADATA_REQUIRED_VERSION:
            raise ReleaseValidationError(f"v{version} 來源樹缺少 {RETIREMENT_METADATA_REL}，無法決定安裝包形狀")
        return {"retired": False}
    module = _retirement_module()
    try:
        return module.load_retirement(path)
    except module.HarnessError as exc:
        raise ReleaseValidationError(f"{RETIREMENT_METADATA_REL} 無效：{exc}") from exc


def bundle_plan(source_root: Path, stage: str) -> dict[str, Any]:
    """以來源樹的退役 metadata 查 bundle_plan 規則表（非 dev）；規則表拒絕的組合轉成 ReleaseValidationError。"""
    module = _retirement_module()
    try:
        return module.bundle_plan(stage, _load_retirement(source_root), dev=False)
    except module.HarnessError as exc:
        raise ReleaseValidationError(f"退役 metadata 不允許建置 stage {stage} 的正式安裝包：{exc}") from exc


def release_bundle_plan(source_root: Path) -> dict[str, Any]:
    """回傳這棵來源樹唯一可發布的安裝包規劃：未退役為 Stage 2，退役為 Stage 3。"""
    retired = _load_retirement(source_root)["retired"]
    plan = bundle_plan(source_root, "3" if retired else "2")
    if plan["publishable"] is not True:
        raise ReleaseValidationError(f"stage {plan['stage']} 不可發布")
    return plan


def rc_candidates(releases: Sequence[Mapping[str, Any]], version: str) -> list[str]:
    """回傳同一版本且已發布為 prerelease 的 RC tag，按 RC 序號由新至舊排列。"""
    found: dict[int, str] = {}
    for item in releases:
        if item.get("isDraft") is True or item.get("isPrerelease") is not True:
            continue
        tag = item.get("tagName")
        if not isinstance(tag, str):
            continue
        try:
            parsed = parse_tag(tag)
        except ReleaseValidationError:
            continue
        if parsed.kind == "rc" and parsed.version == version and parsed.rc_number is not None:
            found[parsed.rc_number] = tag
    return [found[number] for number in sorted(found, reverse=True)]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _bundle_asset_name(version: str, platform: str) -> str:
    if platform == "linux":
        return f"serialwrap-{version}-linux-x86_64.tar.gz"
    if platform == "windows":
        return f"serialwrap-{version}-windows-x86_64.zip"
    raise ReleaseValidationError(f"不支援的 bundle 平台：{platform}")


def linux_xz_asset_name(version: str) -> str:
    """Linux 安裝包的 xz 版本（v053 E3 P4）：內容與 tar.gz 逐檔相同。"""
    return f"serialwrap-{version}-linux-x86_64{LINUX_XZ_SUFFIX}"


def _symbol_dir_name(version: str, platform: str) -> str:
    if platform not in BUNDLE_PLATFORMS:
        raise ReleaseValidationError(f"不支援的符號資產平台：{platform}")
    return f"serialwrap-{version}-{platform}-x86_64-debug"


def symbol_asset_name(version: str, platform: str) -> str:
    """符號資產檔名（v053 S3）：與安裝包分開發布，頂層目錄為同名去掉副檔名。"""
    suffix = ".tar.gz" if platform == "linux" else ".zip"
    return _symbol_dir_name(version, platform) + suffix


def expected_asset_names(version: str, kind: str) -> set[str]:
    """tag、RC、補傳三條路徑共用的發布資產白名單（0.5.3 起含 Linux tar.xz）。"""
    if kind not in {"rc", "release"}:
        raise ReleaseValidationError(f"不支援的發布種類：{kind}")
    guide_name = "RC-INSTALL.md" if kind == "rc" else "RELEASE-INSTALL.md"
    return {
        *(_bundle_asset_name(version, platform) for platform in BUNDLE_PLATFORMS),
        linux_xz_asset_name(version),
        *(symbol_asset_name(version, platform) for platform in BUNDLE_PLATFORMS),
        share_bootstrap.asset_name(version),
        guide_name,
        "SHA256SUMS",
    }


def _check_retired_manifest(manifest: Mapping[str, Any], *, plan: Mapping[str, Any], source: str) -> None:
    """退役包：必須帶退役標記與 state_schema，且不得是 dev 建置或留有 Python runtime／委派欄位。"""
    if manifest.get("retirement") != plan["manifest_retirement"]:
        raise ReleaseValidationError(f"{source} manifest 缺少正確的退役標記：{manifest.get('retirement')!r}")
    if "dev_build" in manifest:
        raise ReleaseValidationError(f"{source} manifest 帶有 dev_build，開發建置不得發布")
    components = manifest["components"]
    daemon = components["daemon"]
    leftover = ["python_cli_delegate"] if "python_cli_delegate" in components else []
    leftover += [f"daemon.{name}" for name in ("entry", "runtime", "package") if name in daemon]
    if leftover:
        raise ReleaseValidationError(f"{source} 退役包的 manifest 不得含 Python 欄位：{leftover}")
    if not isinstance(daemon.get("state_schema"), str) or not daemon["state_schema"]:
        raise ReleaseValidationError(f"{source} manifest 缺少 components.daemon.state_schema，既有安裝將無法升級")


def _reject_python_tree(names: Iterable[str], *, source: str) -> None:
    """退役包任何一層都不得有 py/（Python runtime）；Windows 檔案系統不分大小寫，故一律忽略大小寫。"""
    found = sorted(name for name in names if any(part.casefold() == "py" for part in PurePosixPath(name).parts))
    if found:
        raise ReleaseValidationError(f"{source} 退役包不得含 py/：{found[0]}")


def _validate_manifest(
    manifest_raw: bytes, *, version: str, tag_commit: str, source: str, plan: Mapping[str, Any]
) -> dict[str, Any]:
    try:
        manifest = json.loads(manifest_raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ReleaseValidationError(f"{source} release-manifest.json 無法解析：{exc}") from exc
    if not isinstance(manifest, dict):
        raise ReleaseValidationError(f"{source} release-manifest.json 根節點不是 object")
    if manifest.get("bundle_version") != version:
        raise ReleaseValidationError(
            f"{source} manifest bundle_version={manifest.get('bundle_version')!r}，預期 {version}"
        )
    label = RELEASE_STAGE_LABELS[plan["stage"]]
    if manifest.get("stage") != label:
        raise ReleaseValidationError(
            f"{source} manifest 不是 Stage {plan['stage']}：stage={manifest.get('stage')!r}（預期 {label!r}）"
        )
    if manifest.get("git_revision") != tag_commit:
        raise ReleaseValidationError(
            f"{source} manifest git_revision={manifest.get('git_revision')!r}，tag commit={tag_commit!r}"
        )
    components = manifest.get("components")
    if not isinstance(components, dict):
        raise ReleaseValidationError(f"{source} manifest 缺少 components object")
    for component_name in ("cli", "daemon"):
        component = components.get(component_name)
        if not isinstance(component, dict):
            raise ReleaseValidationError(f"{source} manifest 缺少 components.{component_name}")
        if component.get("implementation") != "rust" or component.get("version") != version:
            raise ReleaseValidationError(
                f"{source} components.{component_name} 必須為 Rust {version}：{component}"
            )
    if plan["retirement_applies"]:
        _check_retired_manifest(manifest, plan=plan, source=source)
    elif "retirement" in manifest:
        raise ReleaseValidationError(f"{source} Stage 2 manifest 不得帶退役標記")
    return manifest


def _safe_archive_path(name: str, *, source: str) -> PurePosixPath:
    if "\\" in name:
        raise ReleaseValidationError(f"{source} archive 含非 POSIX 路徑：{name!r}")
    path = PurePosixPath(name)
    if path.is_absolute() or any(part in {"", ".", ".."} for part in path.parts):
        raise ReleaseValidationError(f"{source} archive 含不安全路徑：{name!r}")
    return path


def _tar_read_mode(archive: Path) -> str:
    """依副檔名選 tar 的解壓方式；不接受自動偵測，避免把錯格式的檔案當成另一種格式讀過去。"""
    return "r:xz" if archive.name.endswith(LINUX_XZ_SUFFIX) else "r:gz"


def _manifest_from_linux_tar(archive: Path, version: str) -> bytes:
    expected = PurePosixPath(f"serialwrap-{version}-linux-x86_64/versions/{version}/release-manifest.json")
    try:
        with tarfile.open(archive, mode=_tar_read_mode(archive)) as tar:
            matches: list[tarfile.TarInfo] = []
            names: set[str] = set()
            for member in tar.getmembers():
                path = _safe_archive_path(member.name, source=archive.name)
                if member.name in names:
                    raise ReleaseValidationError(f"{archive.name} archive 有重複路徑：{member.name}")
                names.add(member.name)
                if path == expected:
                    matches.append(member)
            if len(matches) != 1 or not matches[0].isfile():
                raise ReleaseValidationError(f"{archive.name} 缺少唯一一般檔 {expected}")
            handle = tar.extractfile(matches[0])
            if handle is None:
                raise ReleaseValidationError(f"{archive.name} 無法讀取 {expected}")
            return handle.read()
    except (OSError, tarfile.TarError) as exc:
        raise ReleaseValidationError(f"Linux bundle 無法讀取：{exc}") from exc


def _manifest_from_windows_zip(archive: Path, version: str) -> bytes:
    expected = PurePosixPath(f"serialwrap-{version}-windows-x86_64/versions/{version}/release-manifest.json")
    try:
        with zipfile.ZipFile(archive) as zipped:
            matches: list[zipfile.ZipInfo] = []
            names: set[str] = set()
            for member in zipped.infolist():
                path = _safe_archive_path(member.filename.rstrip("/"), source=archive.name)
                if member.filename in names:
                    raise ReleaseValidationError(f"{archive.name} archive 有重複路徑：{member.filename}")
                names.add(member.filename)
                if path == expected:
                    mode = member.external_attr >> 16
                    if mode & 0o170000 == 0o120000:
                        raise ReleaseValidationError(f"{archive.name} manifest 不得為 symlink")
                    matches.append(member)
            if len(matches) != 1:
                raise ReleaseValidationError(f"{archive.name} 缺少唯一 {expected}")
            return zipped.read(matches[0])
    except (OSError, zipfile.BadZipFile) as exc:
        raise ReleaseValidationError(f"Windows bundle 無法讀取：{exc}") from exc


def _validate_archive_manifest(
    path: Path, platform: str, *, version: str, tag_commit: str, plan: Mapping[str, Any]
) -> dict[str, Any]:
    if platform == "linux":
        raw = _manifest_from_linux_tar(path, version)
    else:
        raw = _manifest_from_windows_zip(path, version)
    manifest = _validate_manifest(raw, version=version, tag_commit=tag_commit, source=platform, plan=plan)
    if plan["retirement_applies"]:
        _reject_python_tree((name for name, _kind, _data in _archive_members(path, platform)), source=path.name)
    return manifest


def _validate_windows_com0com_archive(archive: Path, *, version: str, manifest: Mapping[str, Any]) -> None:
    """拒絕缺少或內容與 manifest 不一致的 Windows com0com 元件。"""
    components = manifest.get("components")
    component = components.get("com0com") if isinstance(components, dict) else None
    if not isinstance(component, dict):
        raise ReleaseValidationError("Windows com0com 元件缺少 components.com0com manifest 區段")
    expected_values = {
        "optional": True,
        "default_selected": False,
        "requires_elevation": True,
        "experimental": True,
        "version": "3.0.0.0",
        "path": "optional/com0com/",
        "license": "GPL-2.0",
        "license_file": "optional/com0com/LICENSE-GPLv2.txt",
        "source_offer_file": "optional/com0com/SOURCE.md",
        "provenance_file": "optional/com0com/PROVENANCE.json",
        "default_pair": ["COM20", "COM21"],
    }
    for key, expected in expected_values.items():
        if component.get(key) != expected:
            raise ReleaseValidationError(
                f"Windows com0com 元件 components.com0com.{key} 不符：{component.get(key)!r}"
            )
    component_sha = component.get("sha256")
    if not isinstance(component_sha, str) or re.fullmatch(r"[0-9a-f]{64}", component_sha) is None:
        raise ReleaseValidationError("Windows com0com 元件 sha256 格式不符")
    helper = component.get("helper")
    if not isinstance(helper, dict):
        raise ReleaseValidationError("Windows com0com 元件 helper 區段缺少或不是 object")
    helper_path = helper.get("path")
    helper_sha = helper.get("sha256")
    if helper_path != "bin/sw-com0com-helper.exe":
        raise ReleaseValidationError(f"Windows com0com 元件 helper.path 不符：{helper_path!r}")
    if not isinstance(helper_sha, str) or re.fullmatch(r"[0-9a-f]{64}", helper_sha) is None:
        raise ReleaseValidationError("Windows com0com 元件 helper.sha256 格式不符")

    root_prefix = f"serialwrap-{version}-windows-x86_64/versions/{version}/"
    component_prefix = root_prefix + "optional/com0com/"
    helper_member_name = root_prefix + helper_path
    records: list[tuple[str, bytes]] = []
    found: dict[str, bytes] = {}
    try:
        with zipfile.ZipFile(archive) as zipped:
            names: set[str] = set()
            for member in zipped.infolist():
                if member.filename in names:
                    raise ReleaseValidationError(
                        f"Windows com0com 元件所在 archive 有重複路徑：{member.filename}"
                    )
                names.add(member.filename)
                _safe_archive_path(member.filename.rstrip("/"), source=archive.name)
                mode = member.external_attr >> 16
                if mode & 0o170000 == 0o120000:
                    raise ReleaseValidationError(
                        f"Windows com0com 元件 archive 不得含 symlink：{member.filename}"
                    )
                if member.is_dir():
                    continue
                if member.filename.startswith(component_prefix):
                    relative = member.filename[len(component_prefix) :]
                    if not relative:
                        raise ReleaseValidationError("Windows com0com 元件 archive 含空檔名")
                    body = zipped.read(member)
                    records.append((relative, body))
                    found[member.filename] = body
                elif member.filename == helper_member_name:
                    found[member.filename] = zipped.read(member)
    except ReleaseValidationError:
        raise
    except (OSError, zipfile.BadZipFile, RuntimeError) as exc:
        raise ReleaseValidationError(f"Windows com0com 元件 archive 無法讀取：{exc}") from exc

    required_members = {
        root_prefix + f"optional/com0com/{name}" for name in COM0COM_REQUIRED_FILES
    }
    required_members.update(
        root_prefix + relative
        for relative in (
            "optional/com0com/LICENSE-GPLv2.txt",
            "optional/com0com/SOURCE.md",
            "optional/com0com/PROVENANCE.json",
        )
    )
    missing = sorted(required_members - set(found))
    if missing:
        raise ReleaseValidationError(f"Windows com0com 元件缺少必要檔案：{missing}")
    if helper_member_name not in found:
        raise ReleaseValidationError(f"Windows com0com 元件缺少 helper：{helper_member_name}")
    if not records:
        raise ReleaseValidationError("Windows com0com 元件目錄為空")
    actual_component_sha = digest_records(component["path"], records)
    if actual_component_sha != component_sha:
        raise ReleaseValidationError(
            f"Windows com0com 元件摘要不符：manifest={component_sha} actual={actual_component_sha}"
        )
    actual_helper_sha = hashlib.sha256(found[helper_member_name]).hexdigest()
    if actual_helper_sha != helper_sha:
        raise ReleaseValidationError(
            f"Windows com0com 元件 helper SHA-256 不符：manifest={helper_sha} actual={actual_helper_sha}"
        )


# 安裝包內不得出現的符號檔（v053 S3：符號另存成獨立資產）。
_SYMBOL_FILE_SUFFIXES = (".debug", ".dbg", ".pdb", ".sym")


def _is_symbol_file(name: str) -> bool:
    base = PurePosixPath(name).name
    return base == release_symbols.MANIFEST_NAME or base.lower().endswith(_SYMBOL_FILE_SUFFIXES)


def _archive_members(archive: Path, platform: str) -> list[tuple[str, str, bytes | None]]:
    """回傳 archive 的 ``(路徑, 型別, 內容)``；型別為 file／dir／link，內容只對一般檔讀出。"""
    members: list[tuple[str, str, bytes | None]] = []
    names: set[str] = set()
    try:
        if platform == "linux":
            with tarfile.open(archive, mode=_tar_read_mode(archive)) as tar:
                for member in tar.getmembers():
                    name = member.name.rstrip("/")
                    _safe_archive_path(name, source=archive.name)
                    if name in names:
                        raise ReleaseValidationError(f"{archive.name} archive 有重複路徑：{name}")
                    names.add(name)
                    if member.isfile():
                        handle = tar.extractfile(member)
                        if handle is None:
                            raise ReleaseValidationError(f"{archive.name} 無法讀取 {name}")
                        members.append((name, "file", handle.read()))
                    elif member.isdir():
                        members.append((name, "dir", None))
                    elif member.issym():
                        members.append((name, "link", None))
                    else:
                        raise ReleaseValidationError(f"{archive.name} 含非一般檔案：{name}")
        else:
            with zipfile.ZipFile(archive) as zipped:
                for member in zipped.infolist():
                    name = member.filename.rstrip("/")
                    _safe_archive_path(name, source=archive.name)
                    if name in names:
                        raise ReleaseValidationError(f"{archive.name} archive 有重複路徑：{name}")
                    names.add(name)
                    mode = member.external_attr >> 16
                    if mode & 0o170000 == 0o120000:
                        raise ReleaseValidationError(f"{archive.name} 不得含 symlink：{name}")
                    if member.is_dir():
                        members.append((name, "dir", None))
                    else:
                        members.append((name, "file", zipped.read(member)))
    except ReleaseValidationError:
        raise
    except (OSError, tarfile.TarError, zipfile.BadZipFile, RuntimeError, EOFError, lzma.LZMAError) as exc:
        raise ReleaseValidationError(f"{archive.name} 無法讀取：{exc}") from exc
    return members


def _tar_entries(archive: Path) -> list[tuple[str, str, int, str, str]]:
    """（路徑, 型別, 權限, link 目標, 內容 SHA-256），順序與 archive 內相同；只允許一般檔、目錄與 symlink。"""
    entries: list[tuple[str, str, int, str, str]] = []
    try:
        with tarfile.open(archive, mode=_tar_read_mode(archive)) as tar:
            for member in tar:
                if member.isfile():
                    handle = tar.extractfile(member)
                    if handle is None:
                        raise ReleaseValidationError(f"{archive.name} 無法讀取 {member.name}")
                    digest = hashlib.sha256()
                    for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                        digest.update(chunk)
                    entries.append((member.name, "file", member.mode, "", digest.hexdigest()))
                elif member.isdir():
                    entries.append((member.name, "dir", member.mode, "", ""))
                elif member.issym():
                    entries.append((member.name, "link", member.mode, member.linkname, ""))
                else:
                    raise ReleaseValidationError(f"{archive.name} 含非一般檔案：{member.name}")
    except ReleaseValidationError:
        raise
    except (OSError, tarfile.TarError, EOFError, lzma.LZMAError) as exc:
        raise ReleaseValidationError(f"{archive.name} 無法讀取：{exc}") from exc
    return entries


def compare_linux_archives(gz_archive: Path, xz_archive: Path) -> int:
    """P4：tar.xz 與 tar.gz 必須逐檔相同（路徑、順序、型別、權限、link 目標、內容）；回傳項目數。"""
    gz_entries = _tar_entries(gz_archive)
    xz_entries = _tar_entries(xz_archive)
    if gz_entries != xz_entries:
        gz_map = {entry[0]: entry for entry in gz_entries}
        xz_map = {entry[0]: entry for entry in xz_entries}
        differing = sorted(name for name in gz_map.keys() | xz_map.keys() if gz_map.get(name) != xz_map.get(name))
        detail = ", ".join(differing[:5]) if differing else "項目順序不同"
        raise ReleaseValidationError(f"{xz_archive.name} 與 {gz_archive.name} 的內容不同：{detail}")
    return len(gz_entries)


def _bundle_binaries(archive: Path, *, version: str, platform: str) -> dict[str, bytes]:
    """讀出安裝包版本根 ``bin/`` 的執行檔；安裝包含任何符號檔即拒收。"""
    top = f"serialwrap-{version}-{platform}-x86_64"
    version_bin = f"{top}/versions/{version}/bin/"
    root_bin = f"{top}/bin/"
    binaries: dict[str, bytes] = {}
    root_binaries: dict[str, bytes] = {}
    for name, kind, data in _archive_members(archive, platform):
        if kind == "file" and _is_symbol_file(name):
            raise ReleaseValidationError(f"{archive.name} 安裝包不得含符號檔：{name}")
        if kind != "file" or data is None:
            continue
        if name.startswith(version_bin) and "/" not in name[len(version_bin):]:
            binaries[f"bin/{name[len(version_bin):]}"] = data
        elif platform == "windows" and name.startswith(root_bin) and name.lower().endswith(".exe"):
            root_binaries[name[len(root_bin):]] = data
    if not binaries:
        raise ReleaseValidationError(f"{archive.name} 缺少 versions/{version}/bin/ 執行檔")
    # Windows 根 bin/ 的 exe 是版本根同名檔的複本，同樣不得帶除錯殘留。
    for name, data in sorted(root_binaries.items()):
        if binaries.get(f"bin/{name}") != data:
            raise ReleaseValidationError(f"{archive.name} 根 bin/{name} 與 versions/{version}/bin/{name} 內容不同")
    return binaries


def _symbol_files(archive: Path, *, version: str, platform: str) -> dict[str, bytes]:
    top = _symbol_dir_name(version, platform)
    files: dict[str, bytes] = {}
    for name, kind, data in _archive_members(archive, platform):
        if name == top and kind == "dir":
            continue
        if not name.startswith(top + "/") or "/" in name[len(top) + 1:] or kind != "file" or data is None:
            raise ReleaseValidationError(f"{archive.name} 符號資產只能含頂層目錄 {top}/ 下的一般檔：{name}")
        files[name[len(top) + 1:]] = data
    return files


def verify_symbol_assets(*, version: str, platform: str, bundle_archive: Path, symbols_archive: Path) -> dict[str, Any]:
    """核對符號資產與同版安裝包配對（Linux build-id／Windows SHA-256），且安裝包不含符號檔。"""
    binaries = _bundle_binaries(bundle_archive, version=version, platform=platform)
    symbols = _symbol_files(symbols_archive, version=version, platform=platform)
    try:
        return release_symbols.verify_pairing(platform=platform, version=version, binaries=binaries, symbols=symbols)
    except release_symbols.SymbolError as exc:
        raise ReleaseValidationError(f"{symbols_archive.name} 符號資產與 {bundle_archive.name} 不配對：{exc}") from exc


def share_script(bundle_archive: Path, tag: str) -> bytes:
    """免安裝分享的腳本（issue 414）：內容只由這份 Windows 安裝包與 tag 決定。"""
    try:
        return share_bootstrap.render(bundle_archive.read_bytes(), tag=tag)
    except (OSError, ValueError, zipfile.BadZipFile) as exc:
        raise ReleaseValidationError(f"無法由 {bundle_archive.name} 產生免安裝分享腳本：{exc}") from exc


def _validate_share_component(archive: Path, platform: str, *, version: str, manifest: Mapping[str, Any]) -> None:
    """components.share.helper 必須指向安裝包內的分享用執行檔，且摘要相符。"""
    path = "bin/serialwrap-share-client" if platform == "linux" else share_bootstrap.HELPER
    data = _bundle_binaries(archive, version=version, platform=platform).get(path)
    record = manifest["components"].get("share")
    helper = record.get("helper") if isinstance(record, dict) else None
    if data is None or helper != {"path": path, "sha256": hashlib.sha256(data).hexdigest()}:
        raise ReleaseValidationError(f"{archive.name} 的 components.share.helper 與 {path} 不符：{helper}")


def _parse_sums(path: Path) -> dict[str, str]:
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise ReleaseValidationError(f"SHA256SUMS 無法讀取：{exc}") from exc
    rows: dict[str, str] = {}
    for line_number, line in enumerate(text.splitlines(), 1):
        match = SHA256_ROW_RE.fullmatch(line)
        if match is None:
            raise ReleaseValidationError(f"SHA256SUMS 第 {line_number} 行格式錯誤：{line!r}")
        name = match.group("name")
        if name in rows:
            raise ReleaseValidationError(f"SHA256SUMS 有重複檔名：{name}")
        rows[name] = match.group("sha")
    return rows


def validate_assets(*, tag: str, version_file: Path, tag_commit: str, assets_dir: Path) -> dict[str, Any]:
    parsed = check_tag_version(tag, version_file)
    plan = release_bundle_plan(version_file.parent)
    if re.fullmatch(r"[0-9a-f]{40}", tag_commit) is None:
        raise ReleaseValidationError(f"tag commit 必須是完整 40 位小寫 Git SHA：{tag_commit!r}")
    if assets_dir.is_symlink() or not assets_dir.is_dir():
        raise ReleaseValidationError(f"release assets 目錄不存在或不是一般目錄：{assets_dir}")
    root = assets_dir.resolve()
    expected_names = expected_asset_names(parsed.version, parsed.kind)
    actual_paths = list(root.iterdir())
    if any(not path.is_file() or path.is_symlink() for path in actual_paths):
        raise ReleaseValidationError("release assets 目錄只允許一般檔案")
    actual_names = {path.name for path in actual_paths}
    if actual_names != expected_names:
        raise ReleaseValidationError(
            f"release asset 集合不符：missing={sorted(expected_names - actual_names)} extra={sorted(actual_names - expected_names)}"
        )
    sums = _parse_sums(root / "SHA256SUMS")
    asset_names = expected_names - {"SHA256SUMS"}
    if set(sums) != asset_names:
        raise ReleaseValidationError(
            f"SHA256SUMS 列表不符：missing={sorted(asset_names - set(sums))} extra={sorted(set(sums) - asset_names)}"
        )
    for name in sorted(asset_names):
        actual_sha = sha256_file(root / name)
        if sums[name] != actual_sha:
            raise ReleaseValidationError(
                f"SHA256 不符：{name} expected={sums[name]} actual={actual_sha}"
            )
    compare_linux_archives(root / _bundle_asset_name(parsed.version, "linux"), root / linux_xz_asset_name(parsed.version))
    manifests = {
        platform: _validate_archive_manifest(
            root / _bundle_asset_name(parsed.version, platform),
            platform,
            version=parsed.version,
            tag_commit=tag_commit,
            plan=plan,
        )
        for platform in BUNDLE_PLATFORMS
    }
    _validate_windows_com0com_archive(
        root / _bundle_asset_name(parsed.version, "windows"),
        version=parsed.version,
        manifest=manifests["windows"],
    )
    for platform in BUNDLE_PLATFORMS:
        verify_symbol_assets(
            version=parsed.version,
            platform=platform,
            bundle_archive=root / _bundle_asset_name(parsed.version, platform),
            symbols_archive=root / symbol_asset_name(parsed.version, platform),
        )
        _validate_share_component(
            root / _bundle_asset_name(parsed.version, platform), platform, version=parsed.version, manifest=manifests[platform],
        )
    share_name = share_bootstrap.asset_name(parsed.version)
    if (root / share_name).read_bytes() != share_script(root / _bundle_asset_name(parsed.version, "windows"), parsed.tag):
        raise ReleaseValidationError(f"{share_name} 不是由這份 Windows 安裝包與 {parsed.tag} 產生的分享腳本")
    return {
        "kind": parsed.kind,
        "version": parsed.version,
        "tag": parsed.tag,
        "tag_commit": tag_commit,
        "git_revision": tag_commit,
        "assets": sorted(asset_names),
        "manifest_stages": {platform: manifests[platform]["stage"] for platform in BUNDLE_PLATFORMS},
    }


def _source_manifest(
    bundle: Path, *, version: str, tag_commit: str, platform: str, plan: Mapping[str, Any]
) -> dict[str, Any]:
    if bundle.is_symlink():
        raise ReleaseValidationError(f"{platform} bundle 根目錄不得為 symlink：{bundle}")
    root = bundle.resolve()
    if not root.is_dir() or root.name != f"serialwrap-{version}-{platform}-x86_64":
        raise ReleaseValidationError(f"{platform} bundle 根目錄名稱或型別錯誤：{bundle}")
    version_root = root / "versions" / version
    manifest_path = version_root / "release-manifest.json"
    if not manifest_path.is_file() or manifest_path.is_symlink():
        raise ReleaseValidationError(f"{platform} bundle 缺少一般檔 versions/{version}/release-manifest.json")
    manifest = _validate_manifest(
        manifest_path.read_bytes(), version=version, tag_commit=tag_commit, source=platform, plan=plan
    )
    if plan["retirement_applies"]:
        _reject_python_tree((path.relative_to(root).as_posix() for path in root.rglob("*")), source=platform)
    return manifest


def _ensure_bundle_paths_in_root(root: Path, bundle: Path, platform: str) -> list[Path]:
    entries = [root, *sorted(bundle.rglob("*"), key=lambda item: item.relative_to(bundle).as_posix())]
    for entry in entries:
        if entry == bundle / ".mkbundle-owner":
            continue
        if entry.is_symlink():
            if platform == "windows":
                raise ReleaseValidationError(f"Windows bundle 不得含 symlink：{entry}")
            try:
                entry.resolve(strict=True).relative_to(bundle.resolve())
            except (OSError, ValueError) as exc:
                raise ReleaseValidationError(f"Linux bundle symlink 無效或逸出 bundle：{entry}") from exc
        elif not entry.is_file() and not entry.is_dir():
            raise ReleaseValidationError(f"bundle 含非一般檔案：{entry}")
    return entries


def _bundle_epoch(root: Path) -> int:
    """打包用的固定時間：版本根 manifest 的 created_at（mkbundle 取 HEAD commit 時間）；讀不到時為 0。"""
    manifests = sorted((root / "versions").glob("*/release-manifest.json")) if (root / "versions").is_dir() else []
    if len(manifests) != 1 or manifests[0].is_symlink():
        return 0
    try:
        created = json.loads(manifests[0].read_text(encoding="utf-8")).get("created_at")
        moment = datetime.datetime.fromisoformat(str(created).replace("Z", "+00:00"))
    except (OSError, ValueError, AttributeError, TypeError):
        return 0
    if moment.tzinfo is None:
        return 0
    return max(0, int(moment.timestamp()))


def _normalized_tarinfo(
    tar: tarfile.TarFile, entry: Path, arcname: str, epoch: int, *, forced_mode: int | None = None,
) -> tarfile.TarInfo:
    """固定時間、擁有者與權限（目錄 0755、可執行檔 0755、其他一般檔 0644），不受建置主機 umask 與檔案時間影響。"""
    info = tar.gettarinfo(str(entry), arcname)
    if info.islnk() or not (info.isfile() or info.isdir() or info.issym()):
        raise ReleaseValidationError(f"Linux bundle 只允許一般檔、目錄與 symlink：{entry}")
    info.mtime = epoch
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    if forced_mode is not None:
        info.mode = forced_mode
    elif info.issym():
        info.mode = 0o777
    elif info.isdir() or info.mode & stat.S_IXUSR:
        info.mode = 0o755
    else:
        info.mode = 0o644
    return info


def _write_reproducible_tar(
    items: Sequence[tuple[Path, str, int | None]], raw_path: Path, *, epoch: int,
) -> None:
    """安裝包與符號檔共用的可重現 PAX tar 寫入器：固定時間、權限與擁有者。"""
    with tarfile.open(raw_path, mode="x", format=tarfile.PAX_FORMAT) as tar:
        for entry, arcname, forced_mode in items:
            info = _normalized_tarinfo(tar, entry, arcname, epoch, forced_mode=forced_mode)
            if info.isfile():
                with entry.open("rb") as handle:
                    tar.addfile(info, handle)
            else:
                tar.addfile(info)


def _compress_reproducible_gzip(raw_path: Path, destination_gz: Path) -> None:
    """固定 gzip header（無檔名、mtime=0、compresslevel=9）。"""
    with raw_path.open("rb") as source, destination_gz.open("xb") as target:
        with gzip.GzipFile(filename="", mode="wb", fileobj=target, compresslevel=9, mtime=0) as packed:
            shutil.copyfileobj(source, packed, 1024 * 1024)


def _renameat2_noreplace(src: str, dst: str) -> int:
    """以 Linux ``renameat2(RENAME_NOREPLACE)`` 原子改名；成功回 0，失敗回 errno（不可用時為 ENOSYS）。"""
    try:
        import ctypes

        libc = ctypes.CDLL(None, use_errno=True)
        func = libc.renameat2
    except (OSError, AttributeError):
        return errno.ENOSYS
    func.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    func.restype = ctypes.c_int
    at_fdcwd, rename_noreplace = -100, 1
    if func(at_fdcwd, os.fsencode(src), at_fdcwd, os.fsencode(dst), rename_noreplace) == 0:
        return 0
    return ctypes.get_errno() or errno.EIO


def _rename_noreplace(src: Path, dst: Path) -> None:
    """原子且不覆寫地把 ``src`` 改名為 ``dst``（檔案或目錄）：目的已存在就拒絕、既有內容不動。

    只依賴「目的不存在才成功」的原語；平台不支援時拒絕交付，絕不退回逐檔複製或遞迴清理已公開的目的。
    """
    if os.name == "nt":
        try:
            os.rename(src, dst)
        except (FileExistsError, PermissionError) as exc:
            if dst.exists() or dst.is_symlink():
                raise ReleaseValidationError(f"輸出已存在，拒絕覆寫：{dst}") from exc
            raise
        return
    code = _renameat2_noreplace(str(src), str(dst))
    if code == 0:
        return
    if code in {errno.EEXIST, errno.ENOTEMPTY}:
        raise ReleaseValidationError(f"輸出已存在，拒絕覆寫：{dst}")
    raise ReleaseValidationError(
        f"此檔案系統或平台不支援原子且不覆寫的交付（errno={code}），拒絕交付：{dst}"
    )


def _deliver_file_no_overwrite(staged: Path, dest: Path) -> None:
    """把暫存成品交付至目的路徑：不覆寫既有檔，且最終檔名永遠是完整檔案（hard link 或原子不覆寫改名）。"""
    try:
        os.link(staged, dest)
        return
    except FileExistsError as exc:
        raise ReleaseValidationError(f"輸出已存在，拒絕覆寫：{dest}") from exc
    except OSError as exc:
        if exc.errno not in {errno.EPERM, errno.ENOTSUP, errno.EOPNOTSUPP, errno.ENOSYS}:
            raise
    # 不支援 hard link：暫存檔與目的同目錄（同一檔案系統），以原子不覆寫改名交付；做不到就在建立最終檔名前拒絕。
    _rename_noreplace(staged, dest)


def _private_stage(out_dir: Path) -> tuple[Path, Path]:
    """建立交付 ``out_dir`` 用的暫存位置，回傳（外層私有目錄，待交付目錄）。

    外層由 ``mkdtemp`` 建成 0700，完成前別人看不到內容；待交付目錄在裡面以一般 ``mkdir`` 建立，權限因此和直接
    ``mkdir(out_dir)`` 相同（依 umask 與繼承的 ACL），交付時不必再改權限。
    """
    stage_root = Path(tempfile.mkdtemp(prefix=f".{out_dir.name}.tmp.", dir=out_dir.parent))
    stage_dir = stage_root / "payload"
    stage_dir.mkdir()
    return stage_root, stage_dir


def _deliver_dir_no_overwrite(stage_dir: Path, out_dir: Path) -> None:
    """把已完成驗證的暫存目錄以一次原子、不覆寫的改名交付為 out_dir。

    out_dir 不先建立、不逐檔填入，也不遞迴清理：衝突時目的目錄（可能含別人的檔案）完全不動，
    中途被終止時 out_dir 名下不是不存在就是完整齊全。
    """
    _rename_noreplace(stage_dir, out_dir)


def package_linux_bundle(bundle: Path, out_dir: Path, *, name: str | None = None) -> tuple[Path, Path]:
    """把 mkbundle 的 Linux bundle 目錄打成 ``<名稱>.tar.gz`` 與 ``<名稱>.tar.xz``（v053 E3 P4、P7）。

    兩者壓的是同一個 tar 串流，所以逐檔相同；條目依路徑排序、時間與擁有者固定，同一個 bundle 打包兩次位元組相同。
    頂層目錄與檔名預設取 bundle 目錄名稱，``name`` 可另行指定（例如升級容器的 bundle 目錄名稱不是發布名稱）。
    mkbundle 的 owner marker 不打包。每次呼叫使用獨占暫存目錄，僅清理自己建立的檔案；以不覆寫既有檔的方式交付成品。
    """
    root = bundle.resolve()
    if bundle.is_symlink() or not root.is_dir():
        raise ReleaseValidationError(f"Linux bundle 根目錄不存在或為 symlink：{bundle}")
    top = name if name is not None else root.name
    if re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", top) is None:
        raise ReleaseValidationError(f"Linux bundle 頂層名稱不合法：{top!r}")
    entries = _ensure_bundle_paths_in_root(root, root, "linux")
    epoch = _bundle_epoch(root)
    if out_dir.exists() and not out_dir.is_dir():
        raise ReleaseValidationError(f"輸出位置不是目錄：{out_dir}")
    out_dir.mkdir(parents=True, exist_ok=True)
    gz_path = out_dir / f"{top}.tar.gz"
    xz_path = out_dir / f"{top}{LINUX_XZ_SUFFIX}"
    for path in (gz_path, xz_path):
        if path.exists() or path.is_symlink():
            raise ReleaseValidationError(f"輸出已存在，拒絕覆寫：{path}")
    stage_dir = Path(tempfile.mkdtemp(prefix=f".{top}.tmp.", dir=out_dir))
    delivered: list[Path] = []
    try:
        raw_path = stage_dir / f"{top}.tar"
        staged_gz = stage_dir / f"{top}.tar.gz"
        staged_xz = stage_dir / f"{top}{LINUX_XZ_SUFFIX}"
        tar_items = [
            (entry, top if entry == root else f"{top}/{entry.relative_to(root).as_posix()}", None)
            for entry in entries
            if entry != root / ".mkbundle-owner"
        ]
        _write_reproducible_tar(tar_items, raw_path, epoch=epoch)
        _compress_reproducible_gzip(raw_path, staged_gz)
        with raw_path.open("rb") as source, staged_xz.open("xb") as target:
            with lzma.LZMAFile(target, mode="wb", format=lzma.FORMAT_XZ, check=lzma.CHECK_CRC64, preset=XZ_PRESET) as packed:
                shutil.copyfileobj(source, packed, 1024 * 1024)
        compare_linux_archives(staged_gz, staged_xz)
        for staged, dest in ((staged_gz, gz_path), (staged_xz, xz_path)):
            _deliver_file_no_overwrite(staged, dest)
            delivered.append(dest)
    except BaseException:
        for path in delivered:
            path.unlink(missing_ok=True)
        raise
    finally:
        shutil.rmtree(stage_dir, ignore_errors=True)
    return gz_path, xz_path


def _zip_date_time(epoch: int) -> tuple[int, int, int, int, int, int]:
    """zip 條目時間（UTC）；zip 無法表示 1980 年以前，取不到 manifest 時間（epoch 0）時用 1980-01-01。"""
    moment = datetime.datetime.fromtimestamp(epoch, datetime.timezone.utc)
    if moment.year < 1980:
        return (1980, 1, 1, 0, 0, 0)
    return (moment.year, moment.month, moment.day, moment.hour, moment.minute, moment.second)


def write_reproducible_zip(
    entries: Sequence[tuple[Path, str]],
    destination: Path,
    *,
    epoch: int,
    normalize_exec_by_ext: bool = True,
) -> Path:
    """安裝包與符號檔共用的可重現 zip 寫入器：固定時間、權限（不受 umask 影響）與平台欄位，獨占暫存不覆寫交付。"""
    if destination.exists() or destination.is_symlink():
        raise ReleaseValidationError(f"輸出已存在，拒絕覆寫：{destination}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    date_time = _zip_date_time(epoch)
    stage_dir = Path(tempfile.mkdtemp(prefix=f".{destination.name}.tmp.", dir=destination.parent))
    try:
        staged = stage_dir / destination.name
        with zipfile.ZipFile(staged, mode="w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zipped:
            for entry, arcname in sorted(entries, key=lambda item: item[1]):
                info = zipfile.ZipInfo(filename=arcname, date_time=date_time)
                info.compress_type = zipfile.ZIP_DEFLATED
                info.create_system = 3
                is_exec = normalize_exec_by_ext and entry.suffix.lower() in {".exe", ".bat", ".cmd"}
                info.external_attr = (0o100755 if is_exec else 0o100644) << 16
                zipped.writestr(info, entry.read_bytes(), compresslevel=9)
        _deliver_file_no_overwrite(staged, destination)
    finally:
        shutil.rmtree(stage_dir, ignore_errors=True)
    return destination


def _package_windows_bundle(bundle: Path, destination: Path) -> None:
    root = bundle.resolve()
    entries = _ensure_bundle_paths_in_root(root, root, "windows")
    # v053 E3 P7／G7：與符號檔及 mkbundle_windows.py 共用可重現 zip 實作，時間取 manifest created_at，權限固定。
    file_entries = [
        (entry, f"{root.name}/{entry.relative_to(root).as_posix()}")
        for entry in entries[1:]
        if entry != root / ".mkbundle-owner" and not entry.is_dir()
    ]
    write_reproducible_zip(file_entries, destination, epoch=_bundle_epoch(root), normalize_exec_by_ext=True)


def _symbols_source(symbols: Path, *, version: str, platform: str) -> list[Path]:
    """符號目錄（mkbundle 的 ``--symbols-out``）：只允許一般檔，owner marker 不打包。"""
    if symbols.is_symlink() or not symbols.is_dir():
        raise ReleaseValidationError(f"{platform} 符號目錄（debug）不存在或不是一般目錄：{symbols}")
    files = []
    for path in sorted(symbols.iterdir()):
        if path.name == release_symbols.OWNER_MARKER:
            continue
        if path.is_symlink() or not path.is_file():
            raise ReleaseValidationError(f"{platform} 符號目錄只允許一般檔案：{path}")
        files.append(path)
    if not any(path.name == release_symbols.MANIFEST_NAME for path in files):
        raise ReleaseValidationError(f"{platform} 符號目錄（debug）缺少 {release_symbols.MANIFEST_NAME}：{symbols}")
    return files


def package_symbols(
    symbols: Path, out_dir: Path, *, version: str, platform: str, epoch: int = 0,
) -> Path:
    """把符號目錄打包成可重現的獨立資產（Linux tar.gz／Windows zip），與安裝包共用同一可重現壓縮實作（G7）。"""
    top = _symbol_dir_name(version, platform)
    files = _symbols_source(symbols, version=version, platform=platform)
    if out_dir.exists() and not out_dir.is_dir():
        raise ReleaseValidationError(f"輸出位置不是目錄：{out_dir}")
    out_dir.mkdir(parents=True, exist_ok=True)
    destination = out_dir / symbol_asset_name(version, platform)
    if destination.exists() or destination.is_symlink():
        raise ReleaseValidationError(f"輸出已存在，拒絕覆寫：{destination}")
    if platform == "linux":
        stage_dir = Path(tempfile.mkdtemp(prefix=f".{top}.tmp.", dir=out_dir))
        try:
            raw_path = stage_dir / f"{top}.tar"
            staged_gz = stage_dir / destination.name
            tar_items = [
                (symbols.resolve(), top, 0o755),
                *((path, f"{top}/{path.name}", 0o644) for path in files),
            ]
            _write_reproducible_tar(tar_items, raw_path, epoch=epoch)
            _compress_reproducible_gzip(raw_path, staged_gz)
            _deliver_file_no_overwrite(staged_gz, destination)
        finally:
            shutil.rmtree(stage_dir, ignore_errors=True)
        return destination
    return write_reproducible_zip(
        [(path, f"{top}/{path.name}") for path in files],
        destination,
        epoch=epoch,
        normalize_exec_by_ext=False,
    )


def _package_symbols(
    symbols: Path, destination: Path, *, version: str, platform: str, epoch: int = 0,
) -> None:
    produced = package_symbols(symbols, destination.parent, version=version, platform=platform, epoch=epoch)
    if produced != destination:
        raise ReleaseValidationError(f"符號資產檔名與預期不符：{produced} != {destination}")


def prepare_rc_assets(
    *,
    tag: str,
    version_file: Path,
    tag_commit: str,
    linux_bundle: Path,
    windows_bundle: Path,
    linux_symbols: Path,
    windows_symbols: Path,
    guide: Path,
    out_dir: Path,
) -> dict[str, Any]:
    parsed = check_tag_version(tag, version_file)
    if parsed.kind != "rc":
        raise ReleaseValidationError(f"RC assets 只能為 v<VERSION>-rc.N tag：{tag}")
    if re.fullmatch(r"[0-9a-f]{40}", tag_commit) is None:
        raise ReleaseValidationError(f"tag commit 必須是完整 40 位小寫 Git SHA：{tag_commit!r}")
    plan = release_bundle_plan(version_file.parent)
    for platform, bundle in (("linux", linux_bundle), ("windows", windows_bundle)):
        _source_manifest(bundle, version=parsed.version, tag_commit=tag_commit, platform=platform, plan=plan)
    for platform, symbols in (("linux", linux_symbols), ("windows", windows_symbols)):
        _symbols_source(symbols, version=parsed.version, platform=platform)
    if not guide.is_file() or guide.is_symlink():
        raise ReleaseValidationError(f"RC 試裝說明不存在或不是一般檔案：{guide}")
    if out_dir.exists() or out_dir.is_symlink():
        raise ReleaseValidationError(f"輸出目錄已存在，拒絕覆寫：{out_dir}")

    out_dir.parent.mkdir(parents=True, exist_ok=True)
    stage_root, stage_dir = _private_stage(out_dir)
    try:
        windows_name = _bundle_asset_name(parsed.version, "windows")
        package_linux_bundle(linux_bundle, stage_dir)
        _package_windows_bundle(windows_bundle, stage_dir / windows_name)
        platform_epochs = {
            "linux": _bundle_epoch(linux_bundle.resolve()),
            "windows": _bundle_epoch(windows_bundle.resolve()),
        }
        for platform, symbols in (("linux", linux_symbols), ("windows", windows_symbols)):
            package_symbols(
                symbols,
                stage_dir,
                version=parsed.version,
                platform=platform,
                epoch=platform_epochs[platform],
            )
        (stage_dir / share_bootstrap.asset_name(parsed.version)).write_bytes(share_script(stage_dir / windows_name, tag))
        shutil.copyfile(guide, stage_dir / "RC-INSTALL.md")
        asset_names = sorted(expected_asset_names(parsed.version, "rc") - {"SHA256SUMS"})
        (stage_dir / "SHA256SUMS").write_text(
            "".join(f"{sha256_file(stage_dir / name)}  {name}\n" for name in asset_names),
            encoding="ascii",
            newline="\n",
        )
        report = validate_assets(tag=tag, version_file=version_file, tag_commit=tag_commit, assets_dir=stage_dir)
        _deliver_dir_no_overwrite(stage_dir, out_dir)
        return report
    finally:
        shutil.rmtree(stage_root, ignore_errors=True)


def prepare_formal_assets(
    *,
    rc_tag: str,
    version_file: Path,
    rc_commit: str,
    release_tag: str,
    assets_dir: Path,
    guide: Path,
    out_dir: Path,
) -> dict[str, Any]:
    """以已驗證 RC 的相同 bundle bytes 建正式版資產，改用正式版說明與 checksum。"""
    parsed_rc = check_tag_version(rc_tag, version_file)
    parsed_release = check_tag_version(release_tag, version_file)
    if parsed_rc.kind != "rc":
        raise ReleaseValidationError(f"來源 tag 必須是 RC：{rc_tag}")
    if parsed_release.kind != "release":
        raise ReleaseValidationError(f"目標 tag 必須是正式版：{release_tag}")
    if parsed_rc.version != parsed_release.version:
        raise ReleaseValidationError("來源 RC 與正式版 tag 必須是相同版本")
    validate_assets(tag=rc_tag, version_file=version_file, tag_commit=rc_commit, assets_dir=assets_dir)
    if not guide.is_file() or guide.is_symlink():
        raise ReleaseValidationError(f"正式版安裝說明不存在或不是一般檔案：{guide}")
    if out_dir.exists() or out_dir.is_symlink():
        raise ReleaseValidationError(f"正式版輸出目錄已存在，拒絕覆寫：{out_dir}")

    out_dir.parent.mkdir(parents=True, exist_ok=True)
    stage_root, stage_dir = _private_stage(out_dir)
    try:
        for name in (
            _bundle_asset_name(parsed_release.version, "linux"),
            linux_xz_asset_name(parsed_release.version),
            _bundle_asset_name(parsed_release.version, "windows"),
        ):
            shutil.copyfile(assets_dir / name, stage_dir / name)
        for platform in BUNDLE_PLATFORMS:
            symbols_name = symbol_asset_name(parsed_release.version, platform)
            shutil.copyfile(assets_dir / symbols_name, stage_dir / symbols_name)
        # 下載位址含 tag，正式版不能沿用 RC 的腳本；釘住的仍是同一份安裝包 bytes。
        (stage_dir / share_bootstrap.asset_name(parsed_release.version)).write_bytes(
            share_script(stage_dir / _bundle_asset_name(parsed_release.version, "windows"), release_tag)
        )
        shutil.copyfile(guide, stage_dir / "RELEASE-INSTALL.md")
        asset_names = sorted(expected_asset_names(parsed_release.version, "release") - {"SHA256SUMS"})
        (stage_dir / "SHA256SUMS").write_text(
            "".join(f"{sha256_file(stage_dir / name)}  {name}\n" for name in asset_names),
            encoding="ascii",
            newline="\n",
        )
        report = validate_assets(
            tag=release_tag, version_file=version_file, tag_commit=rc_commit, assets_dir=stage_dir,
        )
        _deliver_dir_no_overwrite(stage_dir, out_dir)
        return report
    finally:
        shutil.rmtree(stage_root, ignore_errors=True)


def _write_github_output(path: Path | None, values: Mapping[str, str]) -> None:
    if path is not None:
        with path.open("a", encoding="utf-8", newline="\n") as handle:
            for key, value in values.items():
                handle.write(f"{key}={value}\n")


def _cmd_check_tag(args: argparse.Namespace) -> int:
    parsed = check_tag_version(args.tag, args.version_file)
    output = {"kind": parsed.kind, "version": parsed.version, "rc_number": str(parsed.rc_number or "")}
    _write_github_output(args.github_output, output)
    print(json.dumps({"tag": parsed.tag, **output}, sort_keys=True))
    return 0


def _cmd_check_legacy_fallback(args: argparse.Namespace) -> int:
    releases: list[Any] = []
    if args.releases_json is not None:
        releases = json.loads(args.releases_json.read_text(encoding="utf-8"))
    git_tags = args.git_tags_file.read_text(encoding="utf-8").splitlines() if args.git_tags_file is not None else []
    parsed = check_legacy_fallback(args.tag, args.version_file, releases, git_tags)
    print(json.dumps({"allowed": True, "tag": parsed.tag, "version": parsed.version}, sort_keys=True))
    return 0


def _cmd_check_backfill_prereqs(args: argparse.Namespace) -> int:
    try:
        names = args.release_assets_file.read_text(encoding="utf-8").splitlines()
    except OSError as exc:
        raise ReleaseValidationError(f"無法讀取 Release 資產清單：{exc}") from exc
    required_linux = check_windows_backfill_prereqs(
        version=args.version, sums_path=args.sums, release_asset_names=names,
    )
    print(json.dumps({"required_linux": required_linux, "version": args.version}, sort_keys=True))
    return 0


def _cmd_verify_backfill_assets(args: argparse.Namespace) -> int:
    verified = verify_windows_backfill_downloads(version=args.version, download_dir=args.dir)
    print(json.dumps({"verified": verified, "version": args.version}, sort_keys=True))
    return 0


def backfill_command(
    kind: str,
    plan: Mapping[str, Any],
    *,
    repo_root: Path,
    source_root: Path,
    out: Path | None = None,
    com0com_zip: str | None = None,
    zip_path: str | None = None,
    symbols_out: str | None = None,
    symbols_zip_path: str | None = None,
) -> list[str]:
    """Windows 補傳 workflow 實際執行的外部命令（第一個元素是程式），由版本規則唯一決定（G5）。

    - ``-Stage`` 取自目標版本來源樹的退役 metadata，不看觸發 ref；從已退役的 main 補傳 0.5.x 仍建 Stage 2。
    - 0.5.2 以前的舊 tag：建包器、imports 檢查與 smoke 取自該版來源樹；0.5.3 起取自觸發 ref 的 checkout。
    - ``-Com0comZip`` 只在該版支援 com0com 時帶；符號輸出與符號驗證只在 0.5.3 起帶。
    - ``verify-symbols`` 與 ``share-script`` 在沒有符號資產與分享端的版本回傳空清單（workflow 不執行）。
    """
    use_source = bool(plan["use_source_scripts"])
    scripts = (source_root if use_source else repo_root) / "scripts" / "rust"

    def need(value: str | Path | None, label: str) -> str:
        if value is None or str(value) == "":
            raise ReleaseValidationError(f"backfill-argv --kind {kind} 缺少 {label}")
        return str(value)

    if kind == "build":
        argv = [
            "pwsh", "-NoProfile", "-File", str(scripts / "mkbundle-windows.ps1"),
            "-Stage", str(plan["bundle_stage"]), "-Out", need(out, "--out"), "-SourceRoot", str(source_root), "-HostPython", "python",
        ]
        if plan["has_com0com"]:
            argv += ["-Com0comZip", need(com0com_zip, "--com0com-zip")]
        argv += ["-ZipPath", need(zip_path, "--zip-path")]
        if plan["has_symbols"]:
            argv += ["-SymbolsOut", need(symbols_out, "--symbols-out"), "-SymbolsZipPath", need(symbols_zip_path, "--symbols-zip-path")]
        return argv
    if kind == "imports":
        root = Path(need(out, "--out"))
        executables = [root / "bin" / "serialwrap.exe", root / "bin" / "serialwrapd.exe"]
        if plan["has_symbols"]:  # 0.5.3 起才有分享端
            executables.append(root / "versions" / str(plan["version"]) / "bin" / "serialwrap-share.exe")
        return ["python", str(scripts / "check_win_imports.py"), *map(str, executables)]
    if kind == "smoke":
        return [
            "pwsh", "-NoProfile", "-File", str(scripts / "smoke-windows-bundle.ps1"),
            "-Zip", need(zip_path, "--zip-path"), "-Version", str(plan["version"]), "-HostPython", "python",
            "-SourceRoot", str(source_root),
        ]
    if kind == "verify-symbols":
        if not plan["has_symbols"]:
            return []
        return [
            "python", str(repo_root / "scripts" / "rust" / "release_assets.py"), "verify-symbols",
            "--platform", "windows", "--version", str(plan["version"]),
            "--bundle", need(zip_path, "--zip-path"), "--symbols", need(symbols_zip_path, "--symbols-zip-path"),
        ]
    if kind == "share-script":
        if not plan["has_symbols"]:  # 0.5.3 起才有分享端
            return []
        return [
            "python", str(repo_root / "scripts" / "rust" / "release_assets.py"), "share-script",
            "--tag", str(plan["tag"]), "--bundle", need(zip_path, "--zip-path"), "--out", need(out, "--out"),
        ]
    raise ReleaseValidationError(f"未知的 backfill-argv 種類：{kind}")


def _backfill_command_from_args(args: argparse.Namespace) -> list[str]:
    plan = resolve_backfill_plan(tag=args.tag, source_root=args.source_root)
    argv = backfill_command(
        args.kind, plan, repo_root=args.repo_root, source_root=args.source_root, out=args.out,
        com0com_zip=args.com0com_zip, zip_path=args.zip_path,
        symbols_out=args.symbols_out, symbols_zip_path=args.symbols_zip_path,
    )
    for item in argv:
        if "\n" in item or "\r" in item:
            raise ReleaseValidationError(f"參數不得含換行：{item!r}")
    return argv


def _cmd_backfill_argv(args: argparse.Namespace) -> int:
    for item in _backfill_command_from_args(args):
        print(item)
    return 0


def _cmd_backfill_run(args: argparse.Namespace) -> int:
    """執行選出的命令並原樣傳回結束碼：選命令與執行在同一步，workflow 不可能只選了卻沒執行（G5）。"""
    argv = _backfill_command_from_args(args)
    if not argv:
        if args.kind not in {"verify-symbols", "share-script"}:
            raise ReleaseValidationError(f"backfill-run --kind {args.kind} 沒有可執行的命令")
        print(f"{args.tag} 沒有這項資產，不需要執行 {args.kind}")
        return 0
    program = shutil.which(argv[0])
    if program is None:
        raise ReleaseValidationError(f"找不到要執行的程式：{argv[0]}")
    print("執行：" + " ".join(argv), flush=True)
    return subprocess.run([program, *argv[1:]], check=False).returncode


def _cmd_backfill_plan(args: argparse.Namespace) -> int:
    plan = resolve_backfill_plan(tag=args.tag, source_root=args.source_root)
    _write_github_output(
        args.github_env,
        {
            "BACKFILL_PROFILE": plan["profile"],
            "BACKFILL_USE_SOURCE_SCRIPTS": "true" if plan["use_source_scripts"] else "false",
            "BACKFILL_HAS_COM0COM": "true" if plan["has_com0com"] else "false",
            "BACKFILL_HAS_SYMBOLS": "true" if plan["has_symbols"] else "false",
        },
    )
    print(json.dumps(plan, ensure_ascii=False, sort_keys=True))
    return 0


def _cmd_bundle_stage(args: argparse.Namespace) -> int:
    stage = str(release_bundle_plan(args.source_root)["stage"])
    _write_github_output(args.github_output, {"stage": stage})
    print(stage)
    return 0


def _cmd_check_bundle_stage(args: argparse.Namespace) -> int:
    print(json.dumps(bundle_plan(args.source_root, args.stage), ensure_ascii=False, sort_keys=True))
    return 0


def _cmd_list_rc(args: argparse.Namespace) -> int:
    version = read_version_file(args.version_file)
    try:
        releases = json.loads(args.releases_json.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ReleaseValidationError(f"GitHub release 清單無法解析：{exc}") from exc
    if not isinstance(releases, list):
        raise ReleaseValidationError("GitHub release 清單必須是 JSON array")
    for tag in rc_candidates(releases, version):
        print(tag)
    return 0


def _cmd_validate_assets(args: argparse.Namespace) -> int:
    report = validate_assets(
        tag=args.tag,
        version_file=args.version_file,
        tag_commit=args.tag_commit,
        assets_dir=args.assets_dir,
    )
    print(json.dumps(report, ensure_ascii=False, sort_keys=True))
    return 0


def _cmd_prepare(args: argparse.Namespace) -> int:
    report = prepare_rc_assets(
        tag=args.tag,
        version_file=args.version_file,
        tag_commit=args.tag_commit,
        linux_bundle=args.linux_bundle,
        windows_bundle=args.windows_bundle,
        linux_symbols=args.linux_symbols,
        windows_symbols=args.windows_symbols,
        guide=args.guide,
        out_dir=args.out_dir,
    )
    print(json.dumps(report, ensure_ascii=False, sort_keys=True))
    return 0


def _cmd_package_linux(args: argparse.Namespace) -> int:
    gz_path, xz_path = package_linux_bundle(args.bundle, args.out_dir, name=args.name)
    print(json.dumps({"gzip": str(gz_path), "xz": str(xz_path)}, ensure_ascii=False, sort_keys=True))
    return 0


def _cmd_package_symbols(args: argparse.Namespace) -> int:
    if args.bundle is not None:
        epoch = _bundle_epoch(args.bundle.resolve())
    elif args.epoch is not None:
        epoch = max(0, int(args.epoch))
    else:
        epoch = 0
    archive = package_symbols(
        args.symbols, args.out_dir, version=args.version, platform=args.platform, epoch=epoch,
    )
    print(json.dumps({"archive": str(archive), "epoch": epoch, "platform": args.platform}, ensure_ascii=False, sort_keys=True))
    return 0


def _cmd_verify_symbols(args: argparse.Namespace) -> int:
    report = verify_symbol_assets(
        version=args.version, platform=args.platform, bundle_archive=args.bundle, symbols_archive=args.symbols
    )
    print(json.dumps(report, ensure_ascii=False, sort_keys=True))
    return 0


def _cmd_share_script(args: argparse.Namespace) -> int:
    script = share_script(args.bundle, parse_tag(args.tag).tag)
    try:
        with args.out.open("xb") as handle:
            handle.write(script)
    except OSError as exc:
        raise ReleaseValidationError(f"無法寫入 {args.out}：{exc}") from exc
    print(share_bootstrap.notes(script, args.tag), end="")
    return 0


def _cmd_share_notes(args: argparse.Namespace) -> int:
    parsed = parse_tag(args.tag)
    try:
        script = (args.assets_dir / share_bootstrap.asset_name(parsed.version)).read_bytes()
    except OSError as exc:
        raise ReleaseValidationError(f"無法讀取免安裝分享腳本：{exc}") from exc
    print(share_bootstrap.notes(script, parsed.tag), end="")
    return 0


def _cmd_prepare_formal(args: argparse.Namespace) -> int:
    report = prepare_formal_assets(
        rc_tag=args.rc_tag,
        version_file=args.version_file,
        rc_commit=args.rc_commit,
        release_tag=args.tag,
        assets_dir=args.assets_dir,
        guide=args.guide,
        out_dir=args.out_dir,
    )
    print(json.dumps(report, ensure_ascii=False, sort_keys=True))
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="驗證 RC／正式版 release assets")
    commands = parser.add_subparsers(dest="command", required=True)

    check = commands.add_parser("check-tag", help="解析 tag 並核對 VERSION")
    check.add_argument("--tag", required=True)
    check.add_argument("--version-file", type=Path, required=True)
    check.add_argument("--github-output", type=Path)
    check.set_defaults(handler=_cmd_check_tag)

    legacy = commands.add_parser("check-legacy-fallback", help="檢查正式 tag 在無 RC 時是否允許退回舊流程（0.5.3 起拒絕，明列例外除外）")
    legacy.add_argument("--tag", required=True)
    legacy.add_argument("--version-file", type=Path, required=True)
    legacy.add_argument("--releases-json", type=Path, help="gh release list 的輸出；含同版 RC 時不適用例外")
    legacy.add_argument("--git-tags-file", type=Path, help="git tag -l 的輸出；含同版 RC tag 時不適用例外")
    legacy.set_defaults(handler=_cmd_check_legacy_fallback)

    backfill_pre = commands.add_parser("check-backfill-prereqs", help="Windows 補傳上傳前檢查既有 Linux 資產與 SHA256SUMS 齊全")
    backfill_pre.add_argument("--version", required=True)
    backfill_pre.add_argument("--sums", type=Path, required=True)
    backfill_pre.add_argument("--release-assets-file", type=Path, required=True)
    backfill_pre.set_defaults(handler=_cmd_check_backfill_prereqs)

    backfill_verify = commands.add_parser("verify-backfill-assets", help="Windows 補傳上傳後逐一核對必要資產存在與雜湊")
    backfill_verify.add_argument("--version", required=True)
    backfill_verify.add_argument("--dir", type=Path, required=True)
    backfill_verify.set_defaults(handler=_cmd_verify_backfill_assets)

    backfill_plan = commands.add_parser("backfill-plan", help="依 tag 與來源樹決定 Windows 補傳規則並檢查最低支援版本（G5）")
    backfill_plan.add_argument("--tag", required=True)
    backfill_plan.add_argument("--source-root", type=Path, required=True)
    backfill_plan.add_argument("--github-env", type=Path)
    backfill_plan.set_defaults(handler=_cmd_backfill_plan)

    for name, handler, text in (
        ("backfill-argv", _cmd_backfill_argv, "印出 Windows 補傳 workflow 該執行的外部命令（每行一個參數；版本規則唯一來源）"),
        ("backfill-run", _cmd_backfill_run, "選出並執行 Windows 補傳 workflow 的外部命令，傳回該命令的結束碼"),
    ):
        backfill = commands.add_parser(name, help=text)
        backfill.add_argument("--kind", required=True, choices=("build", "imports", "smoke", "verify-symbols", "share-script"))
        backfill.add_argument("--tag", required=True)
        backfill.add_argument("--source-root", type=Path, required=True)
        backfill.add_argument("--repo-root", type=Path, default=Path("."))
        backfill.add_argument("--out", type=Path)
        backfill.add_argument("--com0com-zip")
        backfill.add_argument("--zip-path")
        backfill.add_argument("--symbols-out")
        backfill.add_argument("--symbols-zip-path")
        backfill.set_defaults(handler=handler)

    bundle_stage = commands.add_parser("bundle-stage", help="依來源樹的退役 metadata 印出可發布的建包 stage（2 或 3）")
    bundle_stage.add_argument("--source-root", type=Path, required=True)
    bundle_stage.add_argument("--github-output", type=Path)
    bundle_stage.set_defaults(handler=_cmd_bundle_stage)

    check_stage = commands.add_parser("check-bundle-stage", help="正式建包守門：來源樹的退役 metadata 不允許該 stage 時失敗")
    check_stage.add_argument("--source-root", type=Path, required=True)
    check_stage.add_argument("--stage", required=True)
    check_stage.set_defaults(handler=_cmd_check_bundle_stage)

    list_rc = commands.add_parser("list-rc", help="從 gh release list JSON 選出同版已發布 prerelease")
    list_rc.add_argument("--version-file", type=Path, required=True)
    list_rc.add_argument("--releases-json", type=Path, required=True)
    list_rc.set_defaults(handler=_cmd_list_rc)

    validate = commands.add_parser("validate-assets", help="核對外層 SHA256SUMS 與 Linux／Windows manifest")
    validate.add_argument("--tag", required=True)
    validate.add_argument("--version-file", type=Path, required=True)
    validate.add_argument("--tag-commit", required=True)
    validate.add_argument("--assets-dir", type=Path, required=True)
    validate.set_defaults(handler=_cmd_validate_assets)

    prepare = commands.add_parser("prepare-rc-assets", help="封裝 gate 候選 bundle 為待發布 RC assets，不呼叫 gh")
    prepare.add_argument("--tag", required=True)
    prepare.add_argument("--version-file", type=Path, required=True)
    prepare.add_argument("--tag-commit", required=True)
    prepare.add_argument("--linux-bundle", type=Path, required=True)
    prepare.add_argument("--windows-bundle", type=Path, required=True)
    prepare.add_argument("--linux-symbols", type=Path, required=True, help="Linux 符號目錄（mkbundle --symbols-out）")
    prepare.add_argument("--windows-symbols", type=Path, required=True, help="Windows 符號目錄（mkbundle-windows -SymbolsOut）")
    prepare.add_argument("--guide", type=Path, required=True)
    prepare.add_argument("--out-dir", type=Path, required=True)
    prepare.set_defaults(handler=_cmd_prepare)

    prepare_formal = commands.add_parser(
        "prepare-formal-assets", help="沿用 RC bundle bytes，建立正式版說明與 checksum",
    )
    prepare_formal.add_argument("--rc-tag", required=True)
    prepare_formal.add_argument("--rc-commit", required=True)
    prepare_formal.add_argument("--tag", required=True, help="正式版 tag")
    prepare_formal.add_argument("--version-file", type=Path, required=True)
    prepare_formal.add_argument("--assets-dir", type=Path, required=True, help="已驗證的 RC 資產目錄")
    prepare_formal.add_argument("--guide", type=Path, required=True, help="正式版安裝說明")
    prepare_formal.add_argument("--out-dir", type=Path, required=True)
    prepare_formal.set_defaults(handler=_cmd_prepare_formal)

    package_linux = commands.add_parser(
        "package-linux-bundle", help="把 Linux bundle 目錄打成可重現且逐檔相同的 tar.gz 與 tar.xz（tag 路徑與 RC 共用）",
    )
    package_linux.add_argument("--bundle", type=Path, required=True, help="mkbundle 的輸出目錄（serialwrap-<V>-linux-x86_64）")
    package_linux.add_argument("--out-dir", type=Path, required=True)
    package_linux.add_argument("--name", help="頂層目錄與檔名（預設為 bundle 目錄名稱）")
    package_linux.set_defaults(handler=_cmd_package_linux)

    pkg_symbols = commands.add_parser(
        "package-symbols", help="把符號目錄打成可重現的獨立符號資產（與安裝包共用同一壓縮實作，G7）",
    )
    pkg_symbols.add_argument("--platform", choices=BUNDLE_PLATFORMS, required=True)
    pkg_symbols.add_argument("--version", required=True)
    pkg_symbols.add_argument("--symbols", type=Path, required=True)
    pkg_symbols.add_argument("--out-dir", type=Path, required=True)
    pkg_symbols.add_argument("--bundle", type=Path, help="對應的 bundle 根目錄（取 manifest created_at 作為固定時間）")
    pkg_symbols.add_argument("--epoch", type=int, help="未指定 --bundle 時明確給固定 Unix epoch")
    pkg_symbols.set_defaults(handler=_cmd_package_symbols)

    verify_symbols = commands.add_parser(
        "verify-symbols", help="核對符號資產與同版安裝包配對（Linux build-id／Windows SHA-256），且安裝包不含符號檔",
    )
    verify_symbols.add_argument("--platform", choices=BUNDLE_PLATFORMS, required=True)
    verify_symbols.add_argument("--version", required=True)
    verify_symbols.add_argument("--bundle", type=Path, required=True, help="安裝包 tar.gz／zip")
    verify_symbols.add_argument("--symbols", type=Path, required=True, help="符號資產 -debug.tar.gz／-debug.zip")
    verify_symbols.set_defaults(handler=_cmd_verify_symbols)

    script = commands.add_parser("share-script", help="由 Windows 安裝包產生該 tag 的免安裝分享腳本，並印出 Release 頁面用的一行命令")
    script.add_argument("--tag", required=True)
    script.add_argument("--bundle", type=Path, required=True, help="同一次發布的 Windows 安裝包 zip")
    script.add_argument("--out", type=Path, required=True, help="輸出的 .ps1（不覆寫既有檔）")
    script.set_defaults(handler=_cmd_share_script)

    notes = commands.add_parser("share-notes", help="印出附在 Release 頁面的免安裝分享命令（Markdown）")
    notes.add_argument("--tag", required=True)
    notes.add_argument("--assets-dir", type=Path, required=True)
    notes.set_defaults(handler=_cmd_share_notes)
    return parser


def _utf8_stdio() -> None:
    """Windows runner（release.yml 的 verify-symbols）stdout／stderr 是 cp1252；印中文錯誤前改成 UTF-8。"""
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            reconfigure(encoding="utf-8", errors="backslashreplace")


def main(argv: Sequence[str] | None = None) -> int:
    _utf8_stdio()
    args = build_parser().parse_args(argv)
    try:
        return int(args.handler(args))
    except ReleaseValidationError as exc:
        print(f"release_assets: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
