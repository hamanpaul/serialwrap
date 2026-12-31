#!/usr/bin/env python3
"""Windows 正式 bundle 的組裝輔助（由 scripts/rust/mkbundle-windows.ps1 呼叫）。

子命令：
  isolation    確認 yaml／serial／sw_core 由 bundle runtime 載入（以 bundle runtime `-I -B` 執行）
  fingerprint  印出 bundle 內 sw_core 的程式碼指紋（以 bundle runtime `-I -B` 執行）
  retired-assets  Stage 3：把 skill 與 profiles 複製到版本根 assets\\（以建置機 Python 執行）
  manifest     產生 release-manifest.json 與內層 SHA256SUMS（以 bundle runtime `-I -B` 執行；Stage 3 沒有 bundle
               runtime，改由建置機 Python 執行）
  validate     以 contracts/release_manifest.schema.json 驗證 manifest、核對內層 SHA256SUMS 與禁用字串
               （以含 jsonschema 的建置機 Python 執行）
  zip          把 bundle 根目錄打成 zip（條目一律用 `/`、排除 mkbundle owner marker）

與 Linux 的 mkbundle.sh 組成對齊，但 Windows 版 layout 為 versions/<V>/{bin,py,THIRD-PARTY-LICENSES.txt,release-manifest.json,SHA256SUMS}，
runtime 為 CPython embeddable（py/python.exe），sw_core 位於 py/sw_core（Rust 的 install_layout 固定讀此處）。
Stage 3（Python daemon 退役）沒有 py/，資產改在 assets/（與 mkbundle.sh --stage 3 相同，路徑見 sw-cli pairing.rs 的 RETIRED_*）。
"""

from __future__ import annotations

import argparse
import ast
import datetime
import errno
import hashlib
import importlib.util
import json
import ntpath
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile

OWNER_MARKER = ".mkbundle-owner"
TARGET = "x86_64-pc-windows-gnu"
RETIREMENT_MARKER = {"python_daemon": "removed"}
# 退役包的資產（來源 sw_core/assets/ 之下的相對路徑，版本根放在 assets/ 之下）。
RETIRED_SKILLS = ("skill/SKILL.md", "skill/SKILL_WINDOWS.md")
RETIRED_PROFILES = "profiles"
SHA256SUMS_LINE = re.compile(r"([0-9a-f]{64})  (.+)")


def _load_adjacent_module(name: str):
    """從相鄰腳本載入共用工具，支援 `python -I` 的正式建置呼叫。"""
    module_path = pathlib.Path(__file__).with_name(f"{name}.py")
    spec = importlib.util.spec_from_file_location(f"_serialwrap_{name}", module_path)
    if spec is None or spec.loader is None:
        raise ImportError(f"無法載入相鄰工具：{module_path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _com0com_component_sha256(manifest_dir: pathlib.Path) -> str:
    return _load_adjacent_module("com0com_digest").com0com_component_sha256(
        manifest_dir, "optional/com0com/"
    )


def _missing_com0com_payload(component_dir: pathlib.Path) -> tuple[str, ...]:
    return _load_adjacent_module("extract_com0com").missing_bundle_payload(component_dir)


def _created_at(source: pathlib.Path, revision: str) -> str:
    """v053 E3 P7：manifest 的 created_at 取該 revision 的 commit 時間（UTC），同一組執行檔重組時 manifest 不變。

    來源不是 git checkout（測試替身等）時才退回目前時間。
    """
    try:
        epoch = subprocess.run(
            ["git", "-C", str(source), "log", "-1", "--format=%ct", revision],
            capture_output=True, text=True, check=True,
        ).stdout.strip()
        moment = datetime.datetime.fromtimestamp(int(epoch), datetime.timezone.utc)
    except (OSError, subprocess.CalledProcessError, ValueError):
        moment = datetime.datetime.now(datetime.timezone.utc)
    return moment.isoformat(timespec="seconds").replace("+00:00", "Z")


def sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def rust_daemon_fingerprint(path: pathlib.Path) -> str:
    """回傳 Rust daemon 執行檔 SHA-256 的前 12 位小寫十六進位。"""
    return sha256_file(path)[:12]


def _com0com_manifest_record(vdir: pathlib.Path, component_dir: pathlib.Path, helper: pathlib.Path) -> dict:
    """依 `Com0comComponent` 固定值產生 manifest 區段，並先確認必要檔案存在。"""
    expected_component_dir = (vdir / "optional" / "com0com").resolve()
    component_dir = component_dir.resolve()
    if component_dir != expected_component_dir:
        raise SystemExit(f"com0com 元件目錄必須是 {expected_component_dir}")
    if helper.is_symlink():
        raise SystemExit("com0com helper 不得為 symlink")
    helper = helper.resolve()
    try:
        helper_relative = helper.relative_to(vdir.resolve()).as_posix()
    except ValueError:
        raise SystemExit("com0com helper 必須位於 bundle 版本目錄內") from None
    if helper_relative != "bin/sw-com0com-helper.exe":
        raise SystemExit(f"com0com helper 路徑不符：{helper_relative}")
    if not component_dir.is_dir() or not helper.is_file():
        raise SystemExit("com0com 元件目錄不存在，或 helper 缺少／不是一般檔案")
    metadata_paths = (
        "optional/com0com/LICENSE-GPLv2.txt",
        "optional/com0com/SOURCE.md",
        "optional/com0com/PROVENANCE.json",
    )
    for relative in metadata_paths:
        path = vdir / relative
        if not path.is_file() or path.is_symlink():
            raise SystemExit(f"com0com 元件缺少一般檔：{relative}")
    try:
        component_sha = _com0com_component_sha256(vdir)
    except (OSError, ValueError) as error:
        raise SystemExit(f"com0com 元件摘要計算失敗：{error}") from error
    return {
        "optional": True,
        "default_selected": False,
        "requires_elevation": True,
        "experimental": True,
        "version": "3.0.0.0",
        "path": "optional/com0com/",
        "sha256": component_sha,
        "license": "GPL-2.0",
        "license_file": metadata_paths[0],
        "source_offer_file": metadata_paths[1],
        "provenance_file": metadata_paths[2],
        "helper": {"path": helper_relative, "sha256": sha256_file(helper)},
        "default_pair": ["COM20", "COM21"],
    }


def _validate_com0com_record(vdir: pathlib.Path, component: object, errors: list[str]) -> None:
    """檢查 com0com 固定欄位、必要 payload、授權來源檔與摘要。"""
    if not isinstance(component, dict):
        errors.append("manifest components.com0com 必須是物件")
        return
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
            errors.append(f"com0com 元件 components.com0com.{key} 不符：{component.get(key)!r}")
    for relative in (
        "optional/com0com/LICENSE-GPLv2.txt",
        "optional/com0com/SOURCE.md",
        "optional/com0com/PROVENANCE.json",
    ):
        path = vdir / relative
        if not path.is_file() or path.is_symlink():
            errors.append(f"com0com 元件缺少一般檔：{relative}")
    missing_payload = _missing_com0com_payload(vdir / "optional" / "com0com")
    if missing_payload:
        errors.append("com0com 元件缺少必要 driver payload：" + ", ".join(missing_payload))
    declared_sha = component.get("sha256")
    if not isinstance(declared_sha, str) or re.fullmatch(r"[0-9a-f]{64}", declared_sha) is None:
        errors.append("com0com 元件 components.com0com.sha256 格式不符")
    else:
        try:
            actual_sha = _com0com_component_sha256(vdir)
        except (OSError, ValueError) as error:
            errors.append(f"com0com 元件摘要無法計算：{error}")
        else:
            if actual_sha != declared_sha:
                errors.append(f"com0com 元件摘要不符：{declared_sha} != {actual_sha}")
    helper_record = component.get("helper")
    if not isinstance(helper_record, dict):
        errors.append("com0com 元件 helper 必須是物件")
        return
    helper_path = helper_record.get("path")
    helper_sha = helper_record.get("sha256")
    if helper_path != "bin/sw-com0com-helper.exe":
        errors.append(f"com0com 元件 helper.path 不符：{helper_path!r}")
        return
    if not isinstance(helper_sha, str) or re.fullmatch(r"[0-9a-f]{64}", helper_sha) is None:
        errors.append("com0com 元件 helper.sha256 格式不符")
        return
    helper_file = vdir / helper_path
    if not helper_file.is_file() or helper_file.is_symlink():
        errors.append("com0com 元件 helper 檔不存在或不是一般檔")
    elif sha256_file(helper_file) != helper_sha:
        errors.append("com0com 元件 helper SHA-256 不符")


SHARE_HELPER = "bin/serialwrap-share.exe"


def _share_provider(source: pathlib.Path) -> dict:
    """分享端隧道程式的固定版本（`tools/share/provider.json`）。

    `file` 不寫進 manifest，也沒有產生步驟讀它：免安裝腳本的下載檔名取自 `url` 的最後一段
    （`share_bootstrap.py`），`file` 只在來源檔裡註明那個檔名，兩者必須一致。
    """
    provider = json.loads((source / "tools" / "share" / "provider.json").read_text(encoding="utf-8"))
    return {key: provider[key] for key in ("name", "version", "url", "sha256", "license")}


def _share_manifest_record(vdir: pathlib.Path, source: pathlib.Path) -> dict:
    helper = vdir / SHARE_HELPER
    if helper.is_symlink() or not helper.is_file():
        raise SystemExit(f"缺少分享用執行檔 {SHARE_HELPER}，或不是一般檔案")
    return {"helper": {"path": SHARE_HELPER, "sha256": sha256_file(helper)}, "provider": _share_provider(source)}


def _validate_share_record(vdir: pathlib.Path, component: object, source: pathlib.Path, errors: list[str]) -> None:
    """分享用執行檔必須存在而且與 manifest 相符；隧道程式只登記固定版本，不隨安裝包散布。"""
    try:
        expected = _share_manifest_record(vdir, source)
    except SystemExit as error:
        errors.append(str(error))
        return
    if component != expected:
        errors.append(f"manifest components.share 與實際檔案或 tools/share/provider.json 不符：{component!r}")
    for path in vdir.rglob("*"):
        if path.name.lower().startswith("cloudflared"):
            errors.append(f"安裝包不得包含隧道程式：{path.relative_to(vdir).as_posix()}")


def _version_dir(path: str) -> pathlib.Path:
    return pathlib.Path(path).resolve()


def cmd_fingerprint(args: argparse.Namespace) -> int:
    vdir = _version_dir(args.version_dir)
    import sw_core.version as version

    loaded = pathlib.Path(version.__file__).resolve().parent
    if loaded != vdir / "py" / "sw_core":
        raise SystemExit(f"bundle runtime 載入了非預期 sw_core：{loaded}")
    fingerprint = version.compute_code_fingerprint(str(loaded))
    if not fingerprint or not re.fullmatch(r"[0-9a-f]{12}", fingerprint):
        raise SystemExit(f"程式碼指紋格式不符：{fingerprint!r}")
    print(fingerprint)
    return 0


def cmd_isolation(args: argparse.Namespace) -> int:
    """依賴與 sw_core 都必須由 bundle 載入，sys.path 不得含 bundle 之外的路徑。"""
    import serial
    import sw_core
    import yaml

    root = pathlib.Path(args.py_dir).resolve()
    for name, module in (("yaml", yaml), ("serial", serial), ("sw_core", sw_core)):
        path = pathlib.Path(module.__file__).resolve()
        if not path.is_relative_to(root):
            raise SystemExit(f"{name} 未由 bundle runtime 載入：{path}")
    for entry in sys.path:
        if entry and not pathlib.Path(entry).resolve().is_relative_to(root):
            raise SystemExit(f"sys.path 含 bundle 之外的路徑：{entry}")
    print("runtime isolation ok:", yaml.__file__)
    return 0


def _task_xml_template_sha(service_ctl: pathlib.Path) -> str:
    source = service_ctl.read_text(encoding="utf-8")
    start = source.index("pub const TASK_XML_TEMPLATE: &str = concat!(")
    match = re.search(r"concat!\((.*?)\n\s*\);", source[start:], re.S)
    if match is None:
        raise SystemExit("找不到 TASK_XML_TEMPLATE")
    parts = re.findall(r'^\s*("(?:\\.|[^"\\])*")\s*,?\s*$', match.group(1), re.M)
    if not parts:
        raise SystemExit("render_task_xml 樣板為空")
    template = "".join(ast.literal_eval(part) for part in parts)
    return hashlib.sha256(template.encode("utf-8")).hexdigest()


def build_stage_manifest(
    *,
    version: str,
    stage: str,
    created_at: str,
    target: str,
    git_revision: str,
    contract_revision: str,
    cli_sha: str,
    daemon_launcher_sha: str,
    fingerprint: str,
    runtime_sha: str | None = None,
    py_version: str | None = None,
    package_tree: str | None = None,
    skill_sha: str,
    skill_windows_sha: str,
    profiles_tree: str,
    supervisor_sha: str,
    task_xml_template_sha: str,
    dev: bool = False,
    com0com: dict | None = None,
    share: dict | None = None,
) -> dict:
    """組裝 Windows Stage 1／2／3 release-manifest.json 物件（供 mkbundle-windows 與 gate_prereqs_windows 共用）。

    `runtime_sha`、`py_version`、`package_tree` 描述 bundle 內的 Python runtime，Stage 3 沒有這些欄位。
    """
    rust_daemon = stage in ("2", "3")
    stage_label = ("rust-2-dev" if dev else "rust-2") if stage == "2" else "1A"
    manifest = {
        "schema_version": 1,
        "bundle_version": version,
        "stage": stage_label,
        "created_at": created_at,
        "target": target,
        "git_revision": git_revision,
        "contract_revision": contract_revision,
        "components": {
            "cli": {
                "implementation": "rust",
                "version": version,
                "git_revision": git_revision,
                "path": "bin/serialwrap.exe",
                "sha256": cli_sha,
            },
            "python_cli_delegate": {
                "entry": ["py/python.exe", "-I", "-B", "-m", "sw_core.cli"],
                "tree_sha256": package_tree,
                "runtime_python_version": py_version,
            },
            "daemon": {
                "implementation": "rust" if rust_daemon else "python",
                "version": version,
                "git_revision": git_revision,
                "entry": ["bin/serialwrapd.exe"] if rust_daemon else ["py/python.exe", "-I", "-B", "py/serialwrapd.py"],
                "state_schema": "python-state-v0",
                "code_fingerprint": fingerprint,
                "launcher": {"path": "bin/serialwrapd.exe", "sha256": daemon_launcher_sha},
                "runtime": {
                    "path": "py/python.exe",
                    "python_version": py_version,
                    "sha256": runtime_sha,
                },
                "package": {
                    "name": "serialwrap",
                    "version": version,
                    "wheel_sha256": None,
                    "tree_sha256": package_tree,
                },
            },
            "assets": {
                "skill_sha256": skill_sha,
                "skill_windows_sha256": skill_windows_sha,
                "profiles_sha256": profiles_tree,
            },
            "supervisor": {
                "default_mode": "on-demand",
                "definition_sha256": supervisor_sha,
                "task_xml_template_sha256": task_xml_template_sha,
            },
        },
        "pairing": {"rule": "exact", "cli_version": version, "daemon_version": version},
    }
    if stage == "3":
        # 退役形狀與 mkbundle.sh 相同：只拿掉 Python 相關欄位，state_schema 等其餘欄位沿用上面同一份。
        manifest["stage"] = "3"
        manifest["retirement"] = dict(RETIREMENT_MARKER)
        del manifest["components"]["python_cli_delegate"]
        for name in ("entry", "runtime", "package"):
            del manifest["components"]["daemon"][name]
        if dev:
            manifest["dev_build"] = True
    if com0com is not None:
        manifest["components"]["com0com"] = com0com
    if share is not None:
        manifest["components"]["share"] = share
    return manifest


def cmd_retired_assets(args: argparse.Namespace) -> int:
    """Stage 3：只複製 skill 與 profiles；同目錄的其他資產（wrapper 等）屬 Python 安裝流程，不出貨。"""
    source = pathlib.Path(args.source_root).resolve() / "sw_core" / "assets"
    target = _version_dir(args.version_dir) / "assets"
    if target.exists():
        raise SystemExit(f"退役資產目錄已存在，拒絕覆寫：{target}")
    for path in (*(source / rel for rel in RETIRED_SKILLS), *(source / RETIRED_PROFILES).rglob("*")):
        if path.is_symlink():
            raise SystemExit(f"資產不得為 symlink：{path}")
    (target / "skill").mkdir(parents=True)
    for rel in RETIRED_SKILLS:
        shutil.copyfile(source / rel, target / rel)
    shutil.copytree(
        source / RETIRED_PROFILES, target / RETIRED_PROFILES, ignore=shutil.ignore_patterns("__pycache__", "*.pyc")
    )
    print(f"retired assets ok: {target}")
    return 0


def cmd_manifest(args: argparse.Namespace) -> int:
    vdir = _version_dir(args.version_dir)
    source = pathlib.Path(args.source_root).resolve()
    version = args.version
    retired = args.stage == "3"
    if retired:
        # 沒有 bundle runtime：由建置機 Python 載入來源樹的 sw_core（`-I` 不含來源路徑，須明確加入）。
        sys.path.insert(0, str(source))
    import sw_core.release_manifest as rm
    import sw_core.version as sv

    py = vdir / "py"
    package = source / "sw_core" if retired else py / "sw_core"
    assets = vdir / "assets" if retired else package / "assets"
    if pathlib.Path(rm.__file__).resolve().parent != package:
        raise SystemExit(f"{'建置機 Python' if retired else 'bundle runtime'} 載入了非預期 sw_core：{rm.__file__}")
    if retired and py.exists():
        raise SystemExit(f"退役包不得含 py/：{py}")

    # tree_sha256 golden：與 Linux mkbundle 相同，先確認實作對得上 contracts。
    import tempfile

    golden = source / "contracts" / "golden" / "tree_sha256.ndjson"
    for number, line in enumerate(golden.read_text(encoding="utf-8").splitlines(), 1):
        fixture = json.loads(line)
        with tempfile.TemporaryDirectory(prefix=".tree-sha256-", dir=vdir) as raw_root:
            root = pathlib.Path(raw_root)
            for relative, content in fixture["files"].items():
                path = root.joinpath(*relative.split("/"))
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(content, encoding="utf-8", newline="")
            actual = rm.tree_sha256(str(root))
            if actual != fixture["tree_sha256"]:
                raise SystemExit(f"tree_sha256 golden #{number} 不符：{actual}")

    expected_py = json.loads((source / "contracts" / "cli_help" / "_meta.json").read_text(encoding="utf-8"))["python_version"]
    py_version = ".".join(str(part) for part in sys.version_info[:3])
    if py_version != expected_py and not retired:  # 只有隨包散布的 runtime 需要與契約版本一致
        raise SystemExit(f"Python 版本不符，預期 {expected_py}，實際 {py_version}")

    cli = vdir / "bin" / "serialwrap.exe"
    launcher = vdir / "bin" / "serialwrapd.exe"
    runtime = py / "python.exe"
    if args.stage in ("2", "3"):
        fingerprint = rust_daemon_fingerprint(launcher)
    else:
        fingerprint = sv.compute_code_fingerprint(str(package))
    if fingerprint != args.expected_fingerprint:
        source_name = "Rust daemon" if args.stage in ("2", "3") else "bundle sw_core"
        raise SystemExit(f"編譯時嵌入的指紋 {args.expected_fingerprint} 與 {source_name} 指紋 {fingerprint} 不一致")

    if (args.com0com_dir is None) != (args.com0com_helper is None):
        raise SystemExit("com0com 元件目錄與 helper 必須同時提供")

    python_fields = {} if retired else {
        "runtime_sha": sha256_file(runtime), "py_version": py_version, "package_tree": rm.package_tree_sha256(),
    }
    profiles_tree = rm.tree_sha256(str(assets / "profiles"))
    daemon_launcher_sha = sha256_file(launcher)
    com0com_record = (
        _com0com_manifest_record(vdir, args.com0com_dir, args.com0com_helper)
        if args.com0com_dir is not None and args.com0com_helper is not None
        else None
    )
    manifest = build_stage_manifest(
        version=version,
        stage=args.stage,
        created_at=_created_at(source, args.git_revision),
        target=TARGET,
        git_revision=args.git_revision,
        contract_revision=args.contract_revision,
        cli_sha=sha256_file(cli),
        daemon_launcher_sha=daemon_launcher_sha,
        fingerprint=fingerprint,
        **python_fields,
        skill_sha=sha256_file(assets / "skill" / "SKILL.md"),
        skill_windows_sha=sha256_file(assets / "skill" / "SKILL_WINDOWS.md"),
        profiles_tree=profiles_tree,
        supervisor_sha=sha256_file(package / "systemd_units.py"),
        task_xml_template_sha=_task_xml_template_sha(source / "crates" / "sw-pal" / "src" / "service_ctl.rs"),
        dev=False,
        com0com=com0com_record,
        share=_share_manifest_record(vdir, source),
    )
    with (vdir / "release-manifest.json").open("w", encoding="utf-8", newline="\n") as handle:
        json.dump(manifest, handle, ensure_ascii=False, indent=2, sort_keys=True)
        handle.write("\n")

    rows = []
    for directory, names, files in os.walk(vdir, followlinks=False):
        for name in files:
            path = pathlib.Path(directory) / name
            relative = path.relative_to(vdir).as_posix()
            if relative in {"release-manifest.json", "SHA256SUMS"}:
                continue
            rows.append((relative, sha256_file(path)))
    rows.sort(key=lambda item: item[0].encode("utf-8"))
    with (vdir / "SHA256SUMS").open("w", encoding="utf-8", newline="\n") as handle:
        for relative, digest in rows:
            handle.write(f"{digest}  {relative}\n")
    print(f"manifest ok; {len(rows)} files in SHA256SUMS; fingerprint {fingerprint}")
    return 0


def parse_sha256sums(text: str) -> tuple[dict[str, str], list[str]]:
    """解析內層 SHA256SUMS；格式錯誤或重複路徑都回報，不靜默覆寫。"""
    listed: dict[str, str] = {}
    errors: list[str] = []
    for line in text.splitlines():
        matched = SHA256SUMS_LINE.fullmatch(line)
        if matched is None:
            errors.append(f"SHA256SUMS 格式不合法：{line!r}")
            continue
        digest, relative = matched.groups()
        if "\\" in relative or relative.startswith("/") or ".." in relative.split("/"):
            errors.append(f"SHA256SUMS 路徑不合法：{relative}")
            continue
        if relative in listed:
            errors.append(f"SHA256SUMS 路徑重複：{relative}")
            continue
        listed[relative] = digest
    return listed, errors


def _validate_retired_layout(root: pathlib.Path, vdir: pathlib.Path, manifest: dict, source: pathlib.Path, errors: list[str]) -> None:
    """退役包：帶標記、非 dev 建置、沒有 py/，assets/ 與來源 sw_core/assets 逐檔相同且摘要與 manifest 相符。"""
    if manifest.get("stage") != "3" or manifest.get("retirement") != RETIREMENT_MARKER:
        errors.append(f"退役標記不符：stage={manifest.get('stage')!r} retirement={manifest.get('retirement')!r}")
    if "dev_build" in manifest:
        errors.append("manifest 帶有 dev_build，不是正式退役包")
    if not manifest["components"].get("daemon", {}).get("state_schema"):
        errors.append("manifest 缺少 components.daemon.state_schema，既有安裝將無法升級")
    for path in root.rglob("*"):
        if path.name.casefold() == "py":
            errors.append(f"退役包不得含 Python runtime：{path.relative_to(root).as_posix()}/（py）")
    declared = manifest["components"].get("assets", {})
    origin, shipped = source / "sw_core" / "assets", vdir / "assets"
    for rel, key in zip(RETIRED_SKILLS, ("skill_sha256", "skill_windows_sha256"), strict=True):
        path = shipped / rel
        if not path.is_file():
            errors.append(f"退役包缺少 assets/{rel}")
        elif sha256_file(path) != declared.get(key) or path.read_bytes() != (origin / rel).read_bytes():
            errors.append(f"assets/{rel} 與 manifest 或來源不符")

    def profiles(root: pathlib.Path) -> dict[str, str]:
        return {
            path.relative_to(root).as_posix(): sha256_file(path)
            for path in root.rglob("*")
            if path.is_file() and "__pycache__" not in path.parts and path.suffix != ".pyc"
        }

    if profiles(shipped / RETIRED_PROFILES) != profiles(origin / RETIRED_PROFILES):
        errors.append(f"assets/{RETIRED_PROFILES} 與來源不符")


def cmd_validate(args: argparse.Namespace) -> int:
    import jsonschema

    root = pathlib.Path(args.bundle_root).resolve()
    vdir = root / "versions" / args.version
    source = pathlib.Path(args.source_root).resolve()
    errors: list[str] = []

    schema = json.loads((source / "contracts" / "release_manifest.schema.json").read_text(encoding="utf-8"))
    manifest = json.loads((vdir / "release-manifest.json").read_text(encoding="utf-8"))
    validator = jsonschema.validators.validator_for(schema)(schema)
    for error in sorted(validator.iter_errors(manifest), key=lambda e: list(e.absolute_path)):
        errors.append(f"manifest schema {list(error.absolute_path)}: {error.message}")
    components = manifest.get("components")
    component = components.get("com0com") if isinstance(components, dict) else None
    if component is None:
        if args.require_com0com:
            errors.append("manifest 缺少 com0com 元件 components.com0com")
    else:
        _validate_com0com_record(vdir, component, errors)
    _validate_share_record(vdir, components.get("share") if isinstance(components, dict) else None, source, errors)
    values = {
        "bundle_version": manifest.get("bundle_version"),
        "components.cli.version": manifest["components"]["cli"]["version"],
        "components.daemon.version": manifest["components"]["daemon"]["version"],
        "pairing.cli_version": manifest["pairing"]["cli_version"],
        "pairing.daemon_version": manifest["pairing"]["daemon_version"],
    }
    for key, value in values.items():
        if value != args.version:
            errors.append(f"manifest {key}={value!r}，預期 {args.version}")
    if manifest.get("stage") == "rust-1b-dev":
        errors.append("manifest 是 delegate-sentinel 測試 bundle")
    if manifest.get("target") != TARGET:
        errors.append(f"manifest target={manifest.get('target')!r}")
    daemon = manifest["components"]["daemon"]
    retired = manifest.get("stage") == "3" or "retirement" in manifest
    if manifest.get("stage") == "rust-2" or retired:
        stage_name = "Stage 3" if retired else "Stage 2"
        expected_fingerprint = rust_daemon_fingerprint(vdir / "bin" / "serialwrapd.exe")
        if daemon.get("implementation") != "rust":
            errors.append(f"{stage_name} daemon implementation 不為 rust")
        if daemon.get("code_fingerprint") != expected_fingerprint:
            errors.append(
                f"{stage_name} daemon code_fingerprint 不等於 launcher SHA-256 前 12 位："
                f"{daemon.get('code_fingerprint')!r} != {expected_fingerprint}"
            )

    sums_text = (vdir / "SHA256SUMS").read_bytes()
    if b"\r" in sums_text:
        errors.append("內層 SHA256SUMS 含 CR（必須 LF 行尾）")
    listed, sums_errors = parse_sha256sums(sums_text.decode("utf-8"))
    errors.extend(sums_errors)
    actual_files = {
        path.relative_to(vdir).as_posix()
        for path in vdir.rglob("*")
        if path.is_file() and path.name not in {"SHA256SUMS", "release-manifest.json"}
    }
    for relative in sorted(actual_files - set(listed)):
        errors.append(f"SHA256SUMS 缺列：{relative}")
    for relative in sorted(set(listed) - actual_files):
        errors.append(f"SHA256SUMS 列出不存在的檔案：{relative}")
    for relative in sorted(actual_files & set(listed)):
        if sha256_file(vdir / relative) != listed[relative]:
            errors.append(f"SHA256SUMS 雜湊不符：{relative}")

    executables = sorted((vdir / "bin").glob("*.exe")) + sorted((root / "bin").glob("*.exe"))
    marker_checker = source / "scripts" / "rust" / "check_test_hook_markers.py"
    checker_command = [sys.executable, "-I", "-B", str(marker_checker)]
    for exe in executables:
        checker_command.extend(("--binary", str(exe)))
    try:
        checked = subprocess.run(
            checker_command,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
    except OSError as exc:
        errors.append(f"無法執行共用測試鉤子檢查器：{exc}")
    else:
        if checked.returncode != 0:
            messages = [line for line in checked.stderr.splitlines() if line]
            errors.extend(messages or [f"共用測試鉤子檢查器失敗 (exit {checked.returncode})"])
    # v053 S3：發布執行檔必須剝除符號，符號檔另存成獨立資產，bundle 內不得出現。
    # 只檢查真的 PE（MZ 開頭）；驗證器自身的測試替身不是 PE，不在剝除守門範圍。
    release_symbols = _load_adjacent_module("release_symbols")
    for exe in executables:
        data = exe.read_bytes()
        if data[:2] != b"MZ":
            continue
        try:
            residue = release_symbols.debug_residue(data)
        except release_symbols.SymbolError as exc:
            errors.append(f"{exe} 無法解析 PE：{exc}")
            continue
        if residue:
            errors.append(f"{exe} 未剝除符號（debug_residue）：{residue}")
    for path in root.rglob("*"):
        if path.is_file() and (
            path.name == release_symbols.MANIFEST_NAME or path.name.lower().endswith((".debug", ".dbg", ".pdb"))
        ):
            errors.append(f"bundle 不得含符號檔：{path}")
    # 建包時已核對清單對應這次連結的套件；這裡確認放進 bundle 的就是那一份（v053 M7）。
    licenses = vdir / "THIRD-PARTY-LICENSES.txt"
    committed = source / "packaging" / "third-party" / "THIRD-PARTY-LICENSES-windows.txt"
    if not licenses.is_file():
        errors.append(f"缺少第三方授權清單 {licenses.name}")
    elif licenses.read_bytes() != committed.read_bytes():
        errors.append(f"第三方授權清單 {licenses.name} 與 packaging/third-party 提交的版本不同")
    for path in root.rglob("delegate_sentinel*"):
        errors.append(f"bundle 含 delegate sentinel：{path}")
    for name in ("serialwrap.exe", "serialwrapd.exe"):
        if sha256_file(root / "bin" / name) != sha256_file(vdir / "bin" / name):
            errors.append(f"bin\\{name} 與 versions\\{args.version}\\bin\\{name} 內容不同")
    if (root / "bin" / "current-release.json").is_file():
        pointer = json.loads((root / "bin" / "current-release.json").read_text(encoding="utf-8"))
        if pointer != {"bundle_version": args.version, "dir": f"versions/{args.version}"}:
            errors.append(f"current-release.json 內容不符：{pointer}")
    else:
        errors.append("缺少 bin/current-release.json")
    if retired:
        _validate_retired_layout(root, vdir, manifest, source, errors)
    elif (vdir / "py" / "python312._pth").is_file():
        pth = (vdir / "py" / "python312._pth").read_text(encoding="utf-8")
        if re.search(r"[A-Za-z]:[\\/]|^/", pth, re.M):
            errors.append("python312._pth 含絕對路徑，bundle 不可搬移")
    else:
        errors.append("缺少 py/python312._pth")

    if errors:
        for message in errors:
            print(f"validate: {message}", file=sys.stderr)
        return 1
    layout = "退役形狀（無 py、assets 相符）" if retired else "._pth 無絕對路徑"
    print(f"validate ok: schema、{len(listed)} 項內層 SHA256SUMS、無測試鉤子、{layout}")
    return 0


def _zip_date_time(root: pathlib.Path) -> tuple[int, int, int, int, int, int]:
    """v053 E3 P7：zip 條目時間取版本根 manifest 的 created_at（UTC），不取檔案 mtime；同內容的樹重組後 zip 位元組相同。

    符號目錄等沒有唯一 manifest 的根，以及 1980 年以前（zip 無法表示）的時間，一律用 1980-01-01。
    """
    manifests = sorted(root.glob("versions/*/release-manifest.json"))
    if len(manifests) == 1 and not manifests[0].is_symlink():
        try:
            created = json.loads(manifests[0].read_text(encoding="utf-8")).get("created_at")
            moment = datetime.datetime.fromisoformat(str(created).replace("Z", "+00:00"))
        except (OSError, ValueError, AttributeError, TypeError):
            moment = None
        if moment is not None and moment.tzinfo is not None:
            moment = moment.astimezone(datetime.timezone.utc)
            if moment.year >= 1980:
                return (moment.year, moment.month, moment.day, moment.hour, moment.minute, moment.second)
    return (1980, 1, 1, 0, 0, 0)


def _win_path_key(raw: str, *, base_dir: str | None = None, check_fs: bool = False) -> str:
    """以 Windows 路徑規則（不區分大小寫、正規化 . / .. 與分隔符）產生可比對鍵。"""
    text = raw.strip()
    if not text:
        raise ValueError("路徑不得為空")
    is_win_drive = len(text) >= 2 and text[0].isalpha() and text[1] == ":"
    is_unc = text.startswith("\\\\") or text.startswith("//")
    if check_fs and not (is_win_drive and os.name != "nt") and not is_unc:
        anchor = base_dir or os.getcwd()
        text = os.path.realpath(os.path.join(anchor, text))
    else:
        converted = text.replace("/", "\\")
        if not (is_win_drive or is_unc or converted.startswith("\\")):
            anchor = (base_dir or os.getcwd()).replace("/", "\\")
            converted = ntpath.join(anchor, converted)
        text = converted
    norm = ntpath.normpath(text.replace("/", "\\"))
    key = norm.casefold()
    if len(key) > 3 or (len(key) > 1 and not (len(key) == 3 and key[1:] == ":\\")):
        key = key.rstrip("\\")
    return key


def _is_same_or_inside(child_key: str, parent_key: str) -> bool:
    if child_key == parent_key:
        return True
    prefix = parent_key if parent_key.endswith("\\") else parent_key + "\\"
    return child_key.startswith(prefix)


def validate_output_paths(
    *,
    out: str,
    symbols_out: str,
    source_root: str,
    prebuilt_bin_dir: str | None = None,
    com0com_zip: str | None = None,
    python_embed_archive: str | None = None,
    zip_path: str | None = None,
    symbols_zip_path: str | None = None,
    base_dir: str | None = None,
    check_fs: bool = True,
) -> list[str]:
    """在任何刪除或寫入之前檢查所有輸出／輸入路徑關係與兩邊目錄所有權（G2）。"""
    errors: list[str] = []
    anchor = base_dir or os.getcwd()
    try:
        out_key = _win_path_key(out, base_dir=anchor, check_fs=check_fs)
        symbols_key = _win_path_key(symbols_out, base_dir=anchor, check_fs=check_fs)
        source_key = _win_path_key(source_root, base_dir=anchor, check_fs=check_fs)
        zip_key = _win_path_key(zip_path, base_dir=anchor, check_fs=check_fs) if zip_path else None
        symbols_zip_key = (
            _win_path_key(symbols_zip_path, base_dir=anchor, check_fs=check_fs) if symbols_zip_path else None
        )
        prebuilt_key = (
            _win_path_key(prebuilt_bin_dir, base_dir=anchor, check_fs=check_fs) if prebuilt_bin_dir else None
        )
        com0com_key = _win_path_key(com0com_zip, base_dir=anchor, check_fs=check_fs) if com0com_zip else None
        embed_key = (
            _win_path_key(python_embed_archive, base_dir=anchor, check_fs=check_fs) if python_embed_archive else None
        )
    except ValueError as exc:
        return [str(exc)]

    # 1. Out 與 SymbolsOut 不可相同或互相包含。
    if _is_same_or_inside(symbols_key, out_key) or _is_same_or_inside(out_key, symbols_key):
        errors.append(f"SymbolsOut 不得與 Out 相同或互相包含：{symbols_out}（Out={out}）")

    # 2. 兩個 zip 輸出必須互異（以 Windows 路徑規則判斷，含大小寫、.、..、正反斜線）。
    if zip_key is not None and symbols_zip_key is not None and zip_key == symbols_zip_key:
        errors.append(f"ZipPath 與 SymbolsZipPath 解析為同一路徑：{zip_path} vs {symbols_zip_path}")

    # 2b. 兩個 zip 輸出不得互為祖先（一個檔案不可能同時是另一個檔案的父目錄）。
    if (
        zip_key is not None
        and symbols_zip_key is not None
        and zip_key != symbols_zip_key
        and (_is_same_or_inside(zip_key, symbols_zip_key) or _is_same_or_inside(symbols_zip_key, zip_key))
    ):
        errors.append(f"ZipPath 與 SymbolsZipPath 互為祖先路徑，無法同時成立：{zip_path} vs {symbols_zip_path}")

    # 3. zip 輸出不得與 Out 或 SymbolsOut 相同或重疊。
    zip_outputs = [
        (label, raw, key)
        for label, raw, key in (
            ("ZipPath", zip_path, zip_key),
            ("SymbolsZipPath", symbols_zip_path, symbols_zip_key),
        )
        if raw is not None and key is not None
    ]
    for label, raw, zkey in zip_outputs:
        if _is_same_or_inside(zkey, out_key) or _is_same_or_inside(out_key, zkey):
            errors.append(f"{label} 不得與 Out 相同或位於 Out 之下：{raw}")
        if _is_same_or_inside(zkey, symbols_key) or _is_same_or_inside(symbols_key, zkey):
            errors.append(f"{label} 不得與 SymbolsOut 相同或位於 SymbolsOut 之下：{raw}")

    # 4. 任何輸出都不得位於輸入樹內；目錄輸出亦不得包含輸入樹。
    input_trees = [("SourceRoot", source_key)]
    if prebuilt_key is not None:
        input_trees.append(("PrebuiltBinDir", prebuilt_key))
    all_outputs: list[tuple[str, str, str, bool]] = [
        ("Out", out, out_key, True),
        ("SymbolsOut", symbols_out, symbols_key, True),
        *((label, raw, key, False) for label, raw, key in zip_outputs),
    ]
    for in_label, in_key in input_trees:
        for out_label, raw, okey, is_dir_out in all_outputs:
            if _is_same_or_inside(okey, in_key):
                errors.append(f"{out_label} 不得位於輸入樹 {in_label} 內：{raw}")
            elif is_dir_out and _is_same_or_inside(in_key, okey):
                errors.append(f"{out_label} 不得包含輸入樹 {in_label}：{raw}")

    # 5. 輸出不得與輸入檔衝突。
    input_files = [
        (label, key)
        for label, key in (("Com0comZip", com0com_key), ("PythonEmbedArchive", embed_key))
        if key is not None
    ]
    for in_label, in_key in input_files:
        for out_label, raw, okey, is_dir_out in all_outputs:
            if okey == in_key or (is_dir_out and _is_same_or_inside(in_key, okey)):
                errors.append(f"{out_label} 不得與輸入檔 {in_label} 衝突：{raw}")

    # 6. 檔案系統所有權與型別檢查（兩邊目錄皆於任何刪除之前確認）。
    if check_fs:
        for label, raw in (("Out", out), ("SymbolsOut", symbols_out)):
            path = pathlib.Path(raw) if os.path.isabs(raw) else pathlib.Path(anchor) / raw
            if path.is_symlink() or (path.exists() and not path.is_dir()):
                errors.append(f"{label} 必須是目錄且不得為 symlink 或一般檔：{path}")
            elif path.is_dir():
                existing = list(path.iterdir())
                if existing and not (path / OWNER_MARKER).is_file():
                    errors.append(f"{label} 非空且不是 mkbundle 建立（缺少 {OWNER_MARKER}）：{path}")
        # 每個輸出的既有祖先都必須是目錄（父路徑是一般檔的輸出不可能建立成功，須在清理既有候選包之前拒絕）。
        for label, raw in (
            ("Out", out), ("SymbolsOut", symbols_out),
            *((lbl, r) for lbl, r, _k in zip_outputs),
        ):
            path = pathlib.Path(raw) if os.path.isabs(raw) else pathlib.Path(anchor) / raw
            for ancestor in path.parents:
                if ancestor.is_symlink() or ancestor.exists():
                    if not ancestor.is_dir():
                        errors.append(f"{label} 的上層路徑不是目錄：{ancestor}（輸出={path}）")
                    break
        for label, raw, _key in zip_outputs:
            path = pathlib.Path(raw) if os.path.isabs(raw) else pathlib.Path(anchor) / raw
            if path.is_dir():
                errors.append(f"{label} 指向既有目錄，無法寫入 zip：{path}")
            elif path.exists() or path.is_symlink():
                errors.append(f"{label} 已存在，拒絕覆寫：{path}")

    return errors


def cmd_check_paths(args: argparse.Namespace) -> int:
    errors = validate_output_paths(
        out=args.out,
        symbols_out=args.symbols_out,
        source_root=args.source_root,
        prebuilt_bin_dir=args.prebuilt_bin_dir,
        com0com_zip=args.com0com_zip,
        python_embed_archive=args.python_embed_archive,
        zip_path=args.zip_path,
        symbols_zip_path=args.symbols_zip_path,
        check_fs=not args.no_fs_check,
    )
    if errors:
        for message in errors:
            print(f"check-paths: {message}", file=sys.stderr)
        return 1
    print("check-paths ok")
    return 0


def _deliver_file_no_overwrite(staged: pathlib.Path, dest: pathlib.Path) -> None:
    """以不覆寫既有檔案的方式交付暫存檔；衝突時保留原檔不改動。"""
    try:
        os.link(staged, dest)
        return
    except FileExistsError:
        raise SystemExit(f"輸出 zip 已存在，拒絕覆寫：{dest}") from None
    except OSError as exc:
        if exc.errno not in {errno.EPERM, errno.EXDEV, errno.ENOTSUP, errno.EOPNOTSUPP}:
            raise
    created = False
    try:
        with staged.open("rb") as src, dest.open("xb") as dst:
            created = True
            shutil.copyfileobj(src, dst, 1024 * 1024)
    except FileExistsError:
        raise SystemExit(f"輸出 zip 已存在，拒絕覆寫：{dest}") from None
    except BaseException:
        if created:
            dest.unlink(missing_ok=True)
        raise


def cmd_zip(args: argparse.Namespace) -> int:
    raw_root = pathlib.Path(args.bundle_root)
    if raw_root.is_symlink() or not raw_root.is_dir():
        raise SystemExit(f"輸入目錄不存在或為 symlink：{raw_root}")
    root = raw_root.resolve()
    out = pathlib.Path(args.output).resolve()
    root_key = _win_path_key(str(root), check_fs=True)
    out_key = _win_path_key(str(out), check_fs=True)
    if _is_same_or_inside(out_key, root_key):
        raise SystemExit(f"輸出 zip 不得位於輸入樹內：{out}（輸入={root}）")
    if out.is_dir():
        raise SystemExit(f"輸出路徑為既有目錄，無法寫入 zip：{out}")
    if out.exists() or out.is_symlink():
        raise SystemExit(f"輸出 zip 已存在，拒絕覆寫：{out}")

    top = root.name
    entries = []
    for directory, names, files in os.walk(root, followlinks=False):
        names.sort()
        for name in sorted(files):
            path = pathlib.Path(directory) / name
            if path.is_symlink():
                raise SystemExit(f"bundle 不得含 symlink：{path}")
            if path.name == OWNER_MARKER and path.parent == root:
                continue
            entries.append((path, f"{top}/{path.relative_to(root).as_posix()}"))
    # G7：與 release_assets.py 的 Windows 安裝包／符號包共用同一可重現 zip 實作（固定時間、權限、不覆寫交付）。
    release_assets = _load_adjacent_module("release_assets")
    epoch_root = pathlib.Path(args.epoch_from).resolve() if args.epoch_from else root
    epoch = release_assets._bundle_epoch(epoch_root)
    try:
        release_assets.write_reproducible_zip(entries, out, epoch=epoch, normalize_exec_by_ext=True)
    except release_assets.ReleaseValidationError as exc:
        raise SystemExit(str(exc)) from None
    print(f"zip ok: {out} ({len(entries)} entries)")
    return 0


def _utf8_stdio() -> None:
    """GitHub hosted Windows runner 的 stdout 是 cp1252，印中文會丟 UnicodeEncodeError。

    腳本以 `python -I` 執行時會忽略 PYTHONIOENCODING，只能在這裡改成 UTF-8。
    """
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is not None:
            reconfigure(encoding="utf-8", errors="backslashreplace")


def main() -> int:
    _utf8_stdio()
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("fingerprint")
    p.add_argument("--version-dir", required=True)
    p.set_defaults(func=cmd_fingerprint)
    p = sub.add_parser("isolation")
    p.add_argument("--py-dir", required=True)
    p.set_defaults(func=cmd_isolation)
    p = sub.add_parser("retired-assets")
    p.add_argument("--version-dir", required=True)
    p.add_argument("--source-root", required=True)
    p.set_defaults(func=cmd_retired_assets)
    p = sub.add_parser("manifest")
    p.add_argument("--version-dir", required=True)
    p.add_argument("--source-root", required=True)
    p.add_argument("--version", required=True)
    p.add_argument("--git-revision", required=True)
    p.add_argument("--contract-revision", required=True)
    p.add_argument("--expected-fingerprint", required=True)
    p.add_argument("--stage", choices=("1", "2", "3"), default="1")
    p.add_argument("--com0com-dir", type=pathlib.Path)
    p.add_argument("--com0com-helper", type=pathlib.Path)
    p.set_defaults(func=cmd_manifest)
    p = sub.add_parser("validate")
    p.add_argument("--bundle-root", required=True)
    p.add_argument("--source-root", required=True)
    p.add_argument("--version", required=True)
    p.add_argument("--require-com0com", action="store_true")
    p.set_defaults(func=cmd_validate)
    p = sub.add_parser("check-paths")
    p.add_argument("--out", required=True)
    p.add_argument("--symbols-out", required=True)
    p.add_argument("--source-root", required=True)
    p.add_argument("--prebuilt-bin-dir")
    p.add_argument("--com0com-zip")
    p.add_argument("--python-embed-archive")
    p.add_argument("--zip-path")
    p.add_argument("--symbols-zip-path")
    p.add_argument("--no-fs-check", action="store_true")
    p.set_defaults(func=cmd_check_paths)
    p = sub.add_parser("zip")
    p.add_argument("--bundle-root", required=True)
    p.add_argument("--output", required=True)
    p.add_argument("--epoch-from", help="從指定 bundle 根目錄讀取 manifest created_at 作為固定時間（供符號 zip 共用）")
    p.set_defaults(func=cmd_zip)
    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
