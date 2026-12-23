"""Stage 3 工具共用的合成測試替身與 fixture builder。"""

from __future__ import annotations

import base64
import io
import gzip
import json
import hashlib
import ast
import os
import platform
import re
import shutil
import stat
import sys
import tarfile
import zlib
from datetime import datetime, timedelta
from pathlib import Path
from pathlib import PurePosixPath
from typing import Any, Callable, Mapping, Sequence, TypeVar
import zipfile

import yaml

from tools.stage3 import jsonio
from tools.stage3.proc import CmdResult


BTREE = "b" * 64
RTREE = "d" * 64
REPO_ROOT = Path(__file__).resolve().parents[1]

T = TypeVar("T")


def ts(day: int, hh: int, mm: int = 0, ss: int = 0) -> str:
    """建立固定 UTC 時區的 Canary 測試時間。"""
    return f"2026-11-{day:02d}T{hh:02d}:{mm:02d}:{ss:02d}+00:00"


def snapshot(
    t_wall: str,
    *,
    host: str = "h1",
    platform: str = "linux",
    boot: str = "b1",
    pid: int | None = 100,
    ok: bool = True,
    artifact: str | None = "art-1",
    artifact_check: str = "verified",
    version: str = "0.9.0",
    wal_healthy: bool = True,
    multi_open: bool = False,
    sessions: Sequence[tuple] = (("COM0", "READY", 1),),
    bundle_tree: str | None = BTREE,
    runtime_tree: str | None = RTREE,
    candidate_round_id: str | None = None,
    archive_sha256: str | None = None,
    context_sha256: str | None = None,
) -> dict[str, Any]:
    """建立符合 Canary 快照帳本形狀的合成紀錄。"""
    session_rows = []
    session_fields = {
        "boot_quiet_remaining_s",
        "ready_reconfirm_pending",
        "ready_reconfirm_failed",
        "command_capable",
        "platform",
        "profile",
        "last_error",
        "last_ready_at",
    }
    for row in sessions:
        com, state, generation = row[:3]
        extra = dict(row[3]) if len(row) > 3 else {}
        session_rows.append(
            {
                "com": com,
                "state": state,
                "bridge_generation": generation,
                "boot_quiet_remaining_s": extra.get("boot_quiet_remaining_s"),
                "ready_reconfirm_pending": extra.get("ready_reconfirm_pending", False),
                "ready_reconfirm_failed": extra.get("ready_reconfirm_failed", False),
                "command_capable": extra.get("command_capable", True),
                "platform": extra.get("platform", "shell"),
                "profile": extra.get("profile"),
                "last_error": extra.get("last_error"),
                "last_ready_at": extra.get("last_ready_at"),
            }
        )
        if extra.keys() - session_fields:
            raise ValueError(f"不支援的 session 額外欄位：{sorted(extra.keys() - session_fields)}")

    record: dict[str, Any] = {
        "type": "snapshot",
        "host_id": host,
        "platform": platform,
        "t_wall": t_wall,
        "boot_id": boot,
        "daemon_ok": ok,
        "daemon_pid": pid,
        "daemon_version": version,
        "daemon_exe_sha256": None,
        "artifact_id": artifact,
        "artifact_check": artifact_check,
        "bundle_tree_sha256": bundle_tree,
        "runtime_tree_sha256": runtime_tree,
        "bundle_version": version,
        "daemon_implementation": "rust",
        "wal_dir": "/synthetic/wal",
        "wal_healthy": wal_healthy,
        "multi_open": multi_open,
        "sessions": session_rows,
        "error": None,
        "candidate_round_id": candidate_round_id,
        "archive_sha256": archive_sha256,
        "context_sha256": context_sha256,
    }
    record["record_id"] = jsonio.record_id(record)
    return record


def policy_dict(**over: Any) -> dict[str, Any]:
    """讀取 repo Canary policy 並套用凍結版測試預設與 dotted-key 覆寫。"""
    path = Path(__file__).resolve().parent / "acceptance" / "canary_policy.json"
    doc = json.loads(path.read_text(encoding="utf-8"))
    doc["status"] = "frozen"
    doc["frozen_by"] = "owner"
    doc["frozen_at"] = "2026-11-01T00:00:00+00:00"
    doc["decision_ref"] = "OD-10-C1"
    for quota in doc["platforms"].values():
        quota["evidence_owner"] = "owner"
        quota["utc_offset_minutes"] = 0
    for dotted_key, value in over.items():
        keys = dotted_key.split(".")
        node = doc
        for key in keys[:-1]:
            node = node[key]
        node[keys[-1]] = value
    return doc


def write_policy(path: Path, **over: Any) -> Path:
    """將 Canary 測試政策寫至指定臨時檔。"""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(policy_dict(**over), ensure_ascii=False, sort_keys=True) + "\n", encoding="utf-8")
    return path


def wal_record(
    seq: int,
    *,
    dir: str = "TX",
    com: str = "COM0",
    source: str = "agent:a",
    cmd_id: str | None = None,
    wall_ts: str = "2026-11-02T01:00:00+00:00",
    meta: dict | None = None,
    loss_flag: bool = False,
    payload: bytes = b"x",
) -> dict[str, Any]:
    """建立 CRC32 與長度依真實 payload 計算的 WAL 紀錄。"""
    body = bytes(payload)
    return {
        "cmd_id": cmd_id,
        "com": com,
        "crc32": f"{zlib.crc32(body) & 0xFFFFFFFF:08x}",
        "dir": dir,
        "len": len(body),
        "loss_flag": bool(loss_flag),
        "meta": dict(meta or {}),
        "mono_ts_ns": max(0, int(seq)) * 1_000_000_000,
        "payload_b64": base64.b64encode(body).decode("ascii"),
        "seq": int(seq),
        "source": source,
        "wall_ts": wall_ts,
    }


def uuid_cmd_id(n: int) -> str:
    """回傳固定寬度的小寫十六進位命令識別碼。"""
    return f"{int(n):032x}"


def write_wal(path: Path, records, *, trailing_newline: bool = True, mode: str = "w") -> None:
    """以穩定排序 JSON 寫出 WAL 行。"""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    lines = [jsonio.dumps_compact(record) for record in records]
    data = "\n".join(lines)
    if trailing_newline and lines:
        data += "\n"
    if mode == "a" and path.exists() and path.stat().st_size:
        with path.open("rb") as fh:
            fh.seek(-1, os.SEEK_END)
            if fh.read(1) != b"\n":
                data = "\n" + data
    with path.open(mode, encoding="utf-8", newline="\n") as fh:
        fh.write(data)


def sha256_text(text: str) -> str:
    """計算 UTF-8 文字內容的 SHA-256。"""
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def sha256_file(path: Path) -> str:
    """轉呼叫 Stage 3 共用檔案雜湊工具。"""
    return jsonio.sha256_file(Path(path))


def tree_sha256(root: Path) -> str:
    """依相對 POSIX 路徑排序，雜湊執行期樹中的一般檔案。"""
    root = Path(root)
    rows: list[str] = []
    for path in sorted(
        root.rglob("*"),
        key=lambda item: item.relative_to(root).as_posix().encode("utf-8"),
    ):
        rel = path.relative_to(root)
        if "__pycache__" in rel.parts or path.suffix == ".pyc":
            continue
        if path.is_symlink():
            raise ValueError(f"不接受執行期樹中的 symlink：{rel.as_posix()}")
        if path.is_file():
            rows.append(f"{rel.as_posix()}\0{sha256_file(path)}\n")
    return hashlib.sha256("".join(rows).encode("utf-8")).hexdigest()


def package_tree_sha256(py_dir: Path) -> str:
    """依 release manifest 契約計算 py/sw_core 子樹，relpath 以 sw_core/ 起頭。"""
    root = Path(py_dir)
    package_root = root / "sw_core"
    rows: list[str] = []
    paths = sorted(
        package_root.rglob("*"),
        key=lambda item: ("sw_core/" + item.relative_to(package_root).as_posix()).encode("utf-8"),
    )
    for path in paths:
        relative = path.relative_to(package_root)
        if "__pycache__" in relative.parts or path.suffix == ".pyc":
            continue
        if path.is_symlink():
            raise ValueError(f"不接受 Python 套件樹中的 symlink：sw_core/{relative.as_posix()}")
        if path.is_file():
            rows.append(f"sw_core/{relative.as_posix()}\0{sha256_file(path)}\n")
    return hashlib.sha256("".join(rows).encode("utf-8")).hexdigest()


def _task_xml_template_sha256() -> str:
    """依 mkbundle.sh 還原 Rust render_task_xml 樣板字串並計算摘要。"""
    source_path = REPO_ROOT / "crates" / "sw-pal" / "src" / "service_ctl.rs"
    source = source_path.read_text(encoding="utf-8")
    start = source.index('pub const TASK_XML_TEMPLATE: &str = concat!(')
    match = re.search(r"concat!\((.*?)\n\s*\);", source[start:], re.S)
    if match is None:
        raise ValueError("找不到 render_task_xml 樣板")
    parts = re.findall(r'^\s*("(?:\\.|[^"\\])*")\s*,?\s*$', match.group(1), re.M)
    if not parts:
        raise ValueError("render_task_xml 樣板為空")
    template = "".join(ast.literal_eval(part) for part in parts)
    return hashlib.sha256(template.encode("utf-8")).hexdigest()


def _write_json(path: Path, value: Any) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(jsonio.dumps_report(value), encoding="utf-8", newline="\n")
    return path


_ROOT_METADATA_FILES = frozenset({"SHA256SUMS", "release-manifest.json"})
# 退役 bundle 的資產位置尚待 Task 16 定案；暫放此目錄並據實計算。刻意不使用
# ``assets/skill/SKILL.md``：Task 3 的樹摘要測試與 Task 16 的正向 fixture 都要在
# make_bundle(stage="3") 之後「新增」該路徑。
RETIRED_ASSET_DIR = "assets/pending-t16"


def _expected_bundle_sums(root: Path) -> str:
    sums = []
    for path in sorted(root.rglob("*"), key=lambda item: item.relative_to(root).as_posix()):
        rel = path.relative_to(root).as_posix()
        if path.is_file() and rel not in _ROOT_METADATA_FILES:
            sums.append(f"{sha256_file(path)}  {rel}\n")
    return "".join(sums)


def refresh_bundle_sums(bundle_dir: Path) -> Path:
    """在 make_bundle 之後新增或改動 bundle 檔案時，重建根目錄 SHA256SUMS。

    Task 16 的正向 fixture 在 make_bundle(stage="3") 之後放入 ``assets/skill/SKILL.md``；
    須在凍結 target 與 rc_archive 之前呼叫本函式。改動 manifest 所指的 component 檔案時，
    呼叫端另須同步更新 release manifest 的對應摘要。
    """
    root = Path(bundle_dir)
    _write_bundle_sums(root)
    return root / "SHA256SUMS"


def _write_bundle_sums(root: Path) -> None:
    """依 bundle 實際檔案重建 SHA256SUMS；只豁免 bundle 根目錄的兩個 metadata 檔。

    比照 scripts/rust/mkbundle.sh 與 crates/sw-cli/src/install_layout.rs：以相對 bundle 根的
    完整路徑判斷，巢狀的同名檔（例如 ``bin/SHA256SUMS``）仍須列入。
    """
    (root / "SHA256SUMS").write_text(_expected_bundle_sums(root), encoding="utf-8", newline="\n")


def make_bundle(
    root: Path,
    *,
    version: str = "0.9.0",
    stage: str = "3",
    cli_impl: str = "rust",
    daemon_impl: str = "rust",
    retirement_marker: bool | None = None,
    target: str = "x86_64-unknown-linux-gnu",
    cli_payload: bytes | None = None,
) -> Path:
    """建立摘要可重算的合成 bundle；不執行其中的 CLI 或 daemon。

    非退役 bundle 的資產沿用部署位置 ``py/sw_core``。Task 16 尚未定案退役 bundle 的
    skill／profiles／supervisor 資產位置；退役 fixture 暫放在 ``RETIRED_ASSET_DIR``，
    其摘要一律按該處實際檔案計算，待 Task 16 定案。退役 bundle 不含
    ``assets/skill/SKILL.md``，供 Task 3／Task 16 在建立後新增。
    """
    root = Path(root)
    root.mkdir(parents=True, exist_ok=True)
    bin_dir = root / "bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    cli = bin_dir / ("serialwrap.exe" if "windows" in target or "win32" in target else "serialwrap")
    daemon = bin_dir / ("serialwrapd.exe" if "windows" in target or "win32" in target else "serialwrapd")
    cli.write_text("#!/usr/bin/env python3\n# 測試用 CLI stub\n", encoding="utf-8", newline="\n")
    daemon.write_text("#!/usr/bin/env python3\n# 測試用 daemon stub\n", encoding="utf-8", newline="\n")
    if cli_payload is not None:
        cli.write_bytes(cli_payload)
    if os.name != "nt":
        cli.chmod(0o755)
        daemon.chmod(0o755)

    include_retirement = stage == "3" if retirement_marker is None else retirement_marker
    runtime = root / "py"
    if daemon_impl == "python" or not include_retirement:
        runtime_bin = runtime / "bin"
        runtime_bin.mkdir(parents=True, exist_ok=True)
        python_runtime = runtime_bin / "python3"
        (runtime / "sw_core").mkdir(parents=True, exist_ok=True)
        python_runtime.write_text("#!/usr/bin/env python3\n", encoding="utf-8", newline="\n")
        if os.name != "nt":
            python_runtime.chmod(0o755)
        (runtime / "serialwrapd.py").write_text("# 測試用 Python daemon\n", encoding="utf-8", newline="\n")
        (runtime / "sw_core" / "__init__.py").write_text("\"\"\"測試用套件。\"\"\"\n", encoding="utf-8", newline="\n")
        (runtime / "sw_core" / "cli.py").write_text("# 測試用 Python CLI\n", encoding="utf-8", newline="\n")

    if include_retirement:
        assets_dir = root / RETIRED_ASSET_DIR
        supervisor = assets_dir / "systemd_units.py"
    else:
        assets_dir = runtime / "sw_core" / "assets"
        supervisor = runtime / "sw_core" / "systemd_units.py"
    skill_dir = assets_dir / "skill"
    profiles = assets_dir / "profiles"
    skill = skill_dir / "SKILL.md"
    skill_win = skill_dir / "SKILL_WINDOWS.md"
    profile = profiles / "default.yaml"
    for path, text in (
        (skill, "# 測試技能\n"),
        (skill_win, "# Windows 測試技能\n"),
        (profile, "defaults: {}\n"),
        (supervisor, "# 測試用 supervisor 定義\n"),
    ):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8", newline="\n")

    revision = "0" * 40
    daemon_component: dict[str, Any] = {
        "implementation": daemon_impl,
        "version": version,
        "git_revision": revision,
        "launcher": {"path": daemon.relative_to(root).as_posix(), "sha256": sha256_file(daemon)},
    }
    if daemon_impl == "python" or not include_retirement:
        # 現行 release manifest schema 對任何 daemon 實作都要求 entry／runtime／package；非退役 Rust
        # daemon 比照 scripts/rust/mkbundle.sh 的 Stage 2 相容欄位，entry 指向 Rust launcher。
        daemon_entry = (
            ["py/bin/python3", "-I", "-B", "py/serialwrapd.py"]
            if daemon_impl == "python"
            else [daemon.relative_to(root).as_posix()]
        )
        daemon_component.update(
            {
                "entry": daemon_entry,
                "runtime": {
                    "path": "py/bin/python3",
                    "python_version": "3.12.0",
                    "sha256": sha256_file(runtime / "bin" / "python3"),
                },
                "package": {
                    "name": "serialwrap",
                    "version": version,
                    "wheel_sha256": None,
                    "tree_sha256": package_tree_sha256(runtime),
                },
            }
        )
    components: dict[str, Any] = {
        "cli": {
            "implementation": cli_impl,
            "version": version,
            "git_revision": revision,
            "path": cli.relative_to(root).as_posix(),
            "sha256": sha256_file(cli),
        },
        "daemon": daemon_component,
        "assets": {
            "skill_sha256": sha256_file(skill),
            "skill_windows_sha256": sha256_file(skill_win),
            "profiles_sha256": tree_sha256(profiles),
        },
        "supervisor": {
            "default_mode": "on-demand",
            "definition_sha256": sha256_file(supervisor),
            "task_xml_template_sha256": _task_xml_template_sha256(),
        },
    }
    if not include_retirement:
        components["python_cli_delegate"] = {
            "entry": ["py/bin/python3", "-I", "-B", "-m", "sw_core.cli"],
            "tree_sha256": package_tree_sha256(runtime),
        }

    manifest: dict[str, Any] = {
        "schema_version": 1,
        "bundle_version": version,
        "stage": stage,
        "created_at": "2026-11-01T00:00:00+00:00",
        "target": target,
        "git_revision": revision,
        "contract_revision": revision,
        "components": components,
        "pairing": {"rule": "exact", "cli_version": version, "daemon_version": version},
    }
    if include_retirement:
        manifest["retirement"] = {"python_daemon": "removed"}
    _write_json(root / "release-manifest.json", manifest)
    _write_bundle_sums(root)
    return root


def _archive_platform(manifest: Mapping[str, Any]) -> str:
    """依 bundle manifest 的 target 選出正式 archive 平台名稱。"""
    target = str(manifest.get("target", "")).casefold()
    if "windows" in target or "win32" in target:
        return "windows"
    if "linux" in target:
        return "linux"
    raise ValueError(f"不支援的測試 bundle target：{target!r}")


def _archive_file_mode(bundle: Path, path: Path, platform_name: str) -> int:
    """回傳不受建立主機 umask 影響的 archive 權限位。"""
    if platform_name == "windows":
        return 0o644
    relative = path.relative_to(bundle).as_posix()
    return 0o755 if relative.startswith("bin/") or relative == "py/bin/python3" else 0o644


def _archive_entries(bundle: Path) -> tuple[str, str, list[tuple[str, Path | None, str, bytes | None]]]:
    """整理版本樹與外層入口，回傳排序前的安全 archive 成員。"""
    bundle = Path(bundle)
    if bundle.is_symlink() or not bundle.is_dir():
        raise ValueError(f"bundle 根必須是一般目錄：{bundle}")
    try:
        manifest = json.loads((bundle / "release-manifest.json").read_text(encoding="utf-8"))
        version = manifest["bundle_version"]
        components = manifest["components"]
        platform_name = _archive_platform(manifest)
        cli_rel = components["cli"]["path"]
        daemon_rel = components["daemon"]["launcher"]["path"]
    except (OSError, UnicodeDecodeError, ValueError, KeyError, TypeError) as exc:
        raise ValueError(f"bundle 缺少可用的 release manifest：{exc}") from exc
    if not isinstance(version, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9.+_-]*", version):
        raise ValueError(f"bundle version 不適合作為 archive 路徑：{version!r}")
    expected_suffix = ".exe" if platform_name == "windows" else ""
    if cli_rel != f"bin/serialwrap{expected_suffix}" or daemon_rel != f"bin/serialwrapd{expected_suffix}":
        raise ValueError("bundle CLI／daemon component 路徑不符 archive 入口契約")

    outer = f"serialwrap-{version}-{platform_name}-x86_64"
    version_root = f"{outer}/versions/{version}"
    entries: list[tuple[str, Path | None, str, bytes | None]] = []
    # 明確列出目錄項目，讓 tar 與 zip 的佈局一致。
    directory_names = {outer, f"{outer}/versions", version_root, f"{outer}/bin"}
    for path in bundle.rglob("*"):
        rel = path.relative_to(bundle).as_posix()
        pure = PurePosixPath(rel)
        if pure.is_absolute() or "\\" in rel or any(part in ("", ".", "..") for part in pure.parts):
            raise ValueError(f"bundle 含不安全相對路徑：{rel!r}")
        if path.is_symlink():
            raise ValueError(f"bundle 版本樹不接受 symlink：{rel}")
        if path.is_dir():
            directory_names.add(f"{version_root}/{rel}")
            continue
        if not path.is_file():
            raise ValueError(f"bundle 含非一般檔案：{rel}")
        entries.append((f"{version_root}/{rel}", path, "file", None))

    for name in directory_names:
        entries.append((name + "/", None, "dir", None))

    if platform_name == "linux":
        for rel in (cli_rel, daemon_rel):
            link_name = f"{outer}/{rel}"
            link_target = f"../versions/{version}/{rel}"
            entries.append((link_name, None, "symlink", link_target.encode("utf-8")))
    else:
        for rel in (cli_rel, daemon_rel):
            source = bundle / Path(*PurePosixPath(rel).parts)
            entries.append((f"{outer}/{rel}", source, "file", None))

    names = [name for name, _, _, _ in entries]
    if len(names) != len(set(names)):
        raise ValueError("archive 成員路徑重複")
    entries.sort(key=lambda item: item[0])
    return platform_name, version, entries


def rc_archive(bundle_dir: Path) -> Path:
    """以固定時間、排序、模式位與外層入口佈局打包 bundle，並回傳 archive 路徑。

    Linux 使用受控相對 symlink 的 tar.gz；Windows 使用 POSIX 成員路徑與入口複本的 zip。
    版本樹只收一般檔案與目錄，archive 位元組取自實際內容，不以 manifest hash 代替。
    """
    bundle = Path(bundle_dir)
    sums_path = bundle / "SHA256SUMS"
    if not sums_path.is_file() or sums_path.read_text(encoding="utf-8") != _expected_bundle_sums(bundle):
        raise ValueError("bundle 的 SHA256SUMS 與實際檔案不符；新增或改動檔案後請先呼叫 refresh_bundle_sums")
    platform_name, version, entries = _archive_entries(bundle)
    archive = bundle.parent / f"{bundle.name}{'.tar.gz' if platform_name == 'linux' else '.zip'}"
    archive.parent.mkdir(parents=True, exist_ok=True)

    if platform_name == "linux":
        # 固定 gzip header，避免時間與輸出檔名進入 archive bytes。
        with archive.open("wb") as raw:
            with gzip.GzipFile(fileobj=raw, mode="wb", filename="", mtime=0, compresslevel=9) as compressed:
                with tarfile.open(fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT) as tar:
                    for name, source, kind, link_target in entries:
                        info = tarfile.TarInfo(name)
                        info.uid = info.gid = 0
                        info.uname = info.gname = ""
                        info.mtime = 0
                        info.pax_headers = {}
                        if kind == "dir":
                            info.type = tarfile.DIRTYPE
                            info.mode = 0o755
                            tar.addfile(info)
                        elif kind == "symlink":
                            info.type = tarfile.SYMTYPE
                            info.mode = 0o777
                            info.linkname = link_target.decode("utf-8") if link_target else ""
                            tar.addfile(info)
                        else:
                            assert source is not None
                            data = source.read_bytes()
                            info.type = tarfile.REGTYPE
                            info.size = len(data)
                            info.mode = _archive_file_mode(bundle, source, platform_name)
                            tar.addfile(info, io.BytesIO(data))
    else:
        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zipped:
            for name, source, kind, _ in entries:
                info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
                info.create_system = 3
                info.flag_bits = 0
                info.compress_type = zipfile.ZIP_STORED if kind == "dir" else zipfile.ZIP_DEFLATED
                if kind == "dir":
                    info.external_attr = (stat.S_IFDIR | 0o755) << 16 | 0x10
                    zipped.writestr(info, b"")
                else:
                    assert source is not None
                    mode = _archive_file_mode(bundle, source, platform_name)
                    info.external_attr = (stat.S_IFREG | mode) << 16
                    zipped.writestr(info, source.read_bytes(), compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
    return archive


def _copy_repo_file(root: Path, rel: str) -> None:
    """逐位元組複製 repo fixture 來源，保留來源格式。"""
    source = REPO_ROOT / rel
    target = root / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, target)


def _copy_seed_attachment(root: Path, rel: str) -> None:
    """逐位元組複製 seed 附件；不正規化行尾。

    ``.gitattributes`` 已把 ``docs/rust-refactor/evidence/**`` 設為 ``-text``，checkout 不會改寫；
    來源位元組若與 source manifest 不符，應在 fixture 構建時由 T1 checker 拒絕，而不是被修好。
    """
    _copy_repo_file(root, rel)


# 指定 seed revision（tools.stage3.required_cases.SEED_REVISION）的 Git blob SHA-256，
# 以 ``git show <SEED_REVISION>:<path> | sha256sum`` 取得並釘在此處，作為與附件、source
# manifest、分母鎖互相獨立的信任來源。若有人在同一 PR 同時改動這些常數、附件、manifest 與鎖，
# 屬 PR 審查治理範圍（比照 Task 1 required_cases 的首版基準），不在本替身的防護範圍內。
_SEED_BLOB_SHA256 = {
    "tests/acceptance/cases.yaml": "b5e70e8c77687a1526e98a77a909bd729817fd67c66f28c4a09fb5d11ed235c6",
    "tests/acceptance/cases.lock.json": "4799a83c655b45c693603704e0fd3b3776f84f04c12b4a4cdd293183e51b861d",
}


def _seed_source_reader(root: Path, revision: str, repo_path: str) -> bytes | None:
    """提供 T1 checker 的指定 revision 來源 bytes。

    取本 repo 已提交的公開 seed 附件，且只在其 SHA-256 等於釘定的指定 blob SHA 時回傳；
    否則回 None，讓 T1 checker 以來源不可得拒絕。純記憶體 fixture 不啟動 Git。
    """
    from tools.stage3 import required_cases

    if revision != required_cases.SEED_REVISION:
        return None
    source = {
        "tests/acceptance/cases.yaml": "cases.yaml",
        "tests/acceptance/cases.lock.json": "cases.lock.json",
    }.get(repo_path)
    if source is None:
        return None
    path = REPO_ROOT / "docs" / "rust-refactor" / "evidence" / "denominators" / source
    if not path.is_file():
        return None
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != _SEED_BLOB_SHA256[repo_path]:
        return None
    return data


def write_fake_repo(root: Path, *, layer: str = "l1.5", acceptance_state: str = "current") -> Path:
    """建立最小假 repo，並只在明示歷史模式時衍生 deferred 接受資料。"""
    if acceptance_state not in {"current", "historical-deferred"}:
        raise ValueError(f"不支援的 acceptance_state：{acceptance_state!r}")
    root = Path(root)
    root.mkdir(parents=True, exist_ok=True)
    files = (
        "contracts/behavior_changes.yaml",
        "tests/acceptance/cases.yaml",
        "tests/acceptance/cases.lock.json",
        "tests/acceptance/stage_exits.json",
        "tests/acceptance/stage3_required_cases.lock.json",
        "docs/rust-refactor/evidence/denominators/source-manifest.json",
        "realhw/acceptance/longrun_acceptance.yaml",
        "realhw/acceptance/longrun_acceptance.schema.json",
    )
    for rel in files:
        _copy_repo_file(root, rel)
    for rel in (
        "docs/rust-refactor/evidence/denominators/cases.yaml",
        "docs/rust-refactor/evidence/denominators/cases.lock.json",
    ):
        _copy_seed_attachment(root, rel)

    if acceptance_state == "historical-deferred":
        # 只改隔離假 repo 的複本；須在 write_ab_manifest 計算 FrozenFile／FrozenTree 前完成。
        from fakes_od09 import write_deferred_acceptance

        write_deferred_acceptance(root / "realhw" / "acceptance" / "longrun_acceptance.yaml")

    stubs = {
        "tools/stage3/__init__.py": "# Stage 3 測試替身\n",
        "tools/uart_stdio_bridge/bridge.py": "# UART bridge 測試替身\n",
        "func-test/runner.py": "# func-test 測試替身\n",
        "regression/plugin.py": "# regression 測試替身\n",
        "realhw/runner.py": "# realhw 測試替身\n",
        "profiles/default.yaml": "defaults: {}\nprofiles: {}\n",
        "regression/testbed.template.yaml": (
            "serialwrap_exe: serialwrap\nbench_lock_path: fake-bench-lock\n"
            "allow_destructive: false\nauthorized_boards: []\n"
            "boards:\n  - com: TEST0\n    alias: fake-dut\n    serial: fake-0\n    platform: shell\n"
            "timeouts: {ready_wait_s: 1}\n"
        ),
    }
    for rel, contents in stubs.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents, encoding="utf-8", newline="\n")
    # 只在匯入 bridge 套件期間暫時加入 sys.path，匯入後還原，避免影響同一 process 後續測試的匯入順序。
    bridge_src = str(REPO_ROOT / "tools" / "uart_stdio_bridge" / "src")
    inserted = bridge_src not in sys.path
    if inserted:
        sys.path.insert(0, bridge_src)
    try:
        from uart_stdio_bridge import TOOL_NAME, __version__
        from uart_stdio_bridge.selftest.checks import CHECK_IDS
    finally:
        if inserted and bridge_src in sys.path:
            sys.path.remove(bridge_src)

    approved = json.loads((REPO_ROOT / "tools" / "uart_stdio_bridge" / "APPROVED_REVISION.json")
                          .read_text(encoding="utf-8"))
    selftest = {
        "schema_version": "bridge-selftest.v1",
        "created_at": "2026-10-21T00:00:00Z",
        "complete": True,
        "not_selected": [],
        "tool": {"name": TOOL_NAME, "version": __version__, "tree_sha256": approved["tree_sha256"]},
        "platform": {"os": platform.system(), "evidence_layer": "posix-pty", "com_pair": None,
                     "evidence_insufficient": []},
        "endpoint": "posix-pty",
        "transport_mode": "virtual_pty",
        "capabilities": {"transport_disconnect": True},
        "checks": [{"id": check_id, "verdict": "PASS", "reason": "合成測試報告",
                    "evidence_dir": None} for check_id in CHECK_IDS],
        "verdict": "PASS",
        "test_overrides": {},
    }
    _write_json(root / "reports" / "bridge-selftest.json", selftest)
    _write_json(root / "realhw" / "config.json", {
        "boards": [{"com": "TEST0", "alias": "fake-dut", "serial": "fake-0", "platform": "shell"}],
        "serialwrap_exe": "serialwrap", "bench_lock_path": "fake-bench-lock",
        "human_frontend": "tmux", "timeouts": {}, "longrun": {},
    })
    from tools.stage3 import required_cases

    result = required_cases.main(
        ["--check"],
        repo_root=root,
        source_reader=lambda revision, repo_path: _seed_source_reader(root, revision, repo_path),
    )
    if result != 0:
        raise ValueError("假 repo 的 Stage 3 逐出口分母鎖或 seed 附件未通過 T1 核對")
    return root


def _set_dotted(doc: dict[str, Any], dotted: str, value: Any) -> None:
    keys = dotted.split(".")
    node: Any = doc
    for key in keys[:-1]:
        node = node[int(key)] if isinstance(node, list) else node[key]
    final = keys[-1]
    if isinstance(node, list):
        node[int(final)] = value
    else:
        node[final] = value


def _destructive_case_ids(repo_root: Path, case_ids: Sequence[str]) -> list[str]:
    """回傳 case_ids 中在假 repo 的 cases.yaml 標為 destructive 的案例。"""
    cases_doc = yaml.safe_load((Path(repo_root) / "tests" / "acceptance" / "cases.yaml").read_text(encoding="utf-8"))
    destructive = {case["case_id"] for case in cases_doc.get("cases", []) if case.get("destructive") is True}
    return sorted(set(case_ids) & destructive)


def write_ab_manifest(
    root: Path,
    *,
    layer: str = "l1.5",
    platform: str = "linux",
    stage: str = "3",
    acceptance_state: str = "current",
    candidate_round_id: str = "00000000000000000000000000000001",
    cli_payload: bytes | None = None,
    **overrides: Any,
) -> Path:
    """建立含真實凍結雜湊、逐出口分母與兩側 bundle 的 A/B manifest。

    Linux 的 L2／L3 預設符合接線設計 IN-1～IN-5（loader 會檢查）；其他層與 Windows 維持原形狀。
    """
    root = write_fake_repo(root, layer=layer, acceptance_state=acceptance_state)
    linux_hardware = platform == "linux" and layer in _HW_TOOL_TREES
    examples = {"l1.5": "ab_manifest.l15.example.json", "l2": "ab_manifest.l2.example.json", "l3": "ab_manifest.l3.example.json"}
    if layer not in examples:
        raise ValueError(f"不支援的測試層級：{layer}")
    example = REPO_ROOT / "tests" / "acceptance" / "examples" / examples[layer]
    doc = json.loads(example.read_text(encoding="utf-8"))
    doc["run_id"] = f"test-{layer.replace('.', '-')}-{platform}"
    doc["layer"] = layer
    doc["platform"] = platform
    doc["stage"] = stage
    doc["contract_revision"] = "0" * 40

    cli_sha_override = overrides.pop("sides.1.cli_sha_override", None)
    if cli_sha_override is not None and not isinstance(cli_sha_override, str):
        raise ValueError("sides.1.cli_sha_override 必須是文字")

    from tools.stage3 import required_cases

    required_lock_path = root / "tests" / "acceptance" / "stage3_required_cases.lock.json"
    required_lock = json.loads(required_lock_path.read_text(encoding="utf-8"))
    required_sha256 = sha256_file(required_lock_path)
    exit_ids = {
        ("l1.5", "linux"): "S3-L15-RELEASE-AB-LINUX",
        ("l1.5", "windows"): "S3-L15-RELEASE-AB-WINDOWS",
        ("l2", "linux"): "S3-L2-FULL-AB-LINUX",
        ("l2", "windows"): "S3-L2-AB-WINDOWS",
        ("l3", "linux"): "S3-L3-P0P1-REMOTE-LINUX",
        ("l3", "windows"): "S3-L3-P0P1-REMOTE-WINDOWS",
    }
    legacy_case_sets = {
        "1A": "cli_1A",
        "1B": "cli_1B",
        "2.1": "slice_2.1",
        "2.2": "slice_2.2",
        "2.3": "slice_2.3",
        "2.4": "slice_2.4",
    }
    if stage not in legacy_case_sets and stage != "3":
        raise ValueError(f"不支援的 A/B manifest 階段：{stage}")
    if stage == "3":
        try:
            exit_item_id = exit_ids[(layer, platform)]
            locked_exit = required_lock["exits"][exit_item_id][platform]
        except (KeyError, TypeError) as exc:
            raise ValueError(f"沒有對應的 Stage 3 逐出口分母：{layer}/{platform}") from exc
        doc["exit_item_id"] = exit_item_id
        doc["case_ids"] = sorted(required_cases.required_for_exit(required_lock, exit_item_id, platform))
        doc["required_case_set"] = locked_exit["required_case_set"]
        doc["required_cases_lock"] = {
            "path": "tests/acceptance/stage3_required_cases.lock.json",
            "sha256": required_sha256,
        }
        doc["required_cases_sha256"] = required_sha256
        catalog_path = root / "tests" / "acceptance" / "stage_exits.json"
        doc["exit_catalog_sha256"] = sha256_file(catalog_path)
    else:
        case_lock = json.loads((root / "tests/acceptance/cases.lock.json").read_text(encoding="utf-8"))
        case_rows = yaml.safe_load((root / "tests/acceptance/cases.yaml").read_text(encoding="utf-8"))["cases"]
        doc["required_case_set"] = legacy_case_sets[stage]
        case_by_id = {row["case_id"]: row for row in case_rows}
        doc["case_ids"] = sorted(
            case_id for case_id in case_lock["sets"][doc["required_case_set"]]
            if case_id in case_by_id
            and str(case_by_id[case_id].get("layer", "")).casefold() == layer
            and platform in case_by_id[case_id].get("platforms", [])
        )
        doc["exit_item_id"] = None
        doc["exit_catalog_sha256"] = None
        doc["candidate_context"] = None
        doc["required_cases_lock"] = None
        doc["required_cases_sha256"] = None

    def frozen_file(rel: str) -> dict[str, str]:
        path = root / rel
        return {"path": rel, "sha256": sha256_file(path)}

    doc["case_list"] = frozen_file("tests/acceptance/cases.yaml")
    doc["case_lock"] = frozen_file("tests/acceptance/cases.lock.json")
    doc["allowed_differences"] = frozen_file("contracts/behavior_changes.yaml")

    tree_paths = {
        "l1.5": ["tools/stage3", "tools/uart_stdio_bridge", "func-test"],
        "l2": ["tools/stage3", "regression"],
        "l3": ["tools/stage3", "realhw"],
    }[layer]
    if linux_hardware:
        tree_paths = list(_HW_TOOL_TREES[layer])
        docker_stub = root / _DOCKER_STUB_PATH
        docker_stub.parent.mkdir(parents=True, exist_ok=True)
        docker_stub.write_bytes(_DOCKER_STUB)
    doc["tools"] = [{"path": rel, "tree_sha256": tree_sha256(root / rel)} for rel in tree_paths]
    profile = frozen_file("profiles/default.yaml")
    doc["profile_files"] = [profile]

    if layer == "l3":
        doc["acceptance"] = frozen_file("realhw/acceptance/longrun_acceptance.yaml")
    else:
        doc["acceptance"] = None

    use_exe = ".exe" if platform == "windows" else ""
    side_rows = []
    candidate_bundle: Path | None = None
    bundle_version = "1.0.0" if stage == "3" else "0.9.0"
    if stage in ("1A", "1B"):
        side_specs = (("A", "baseline", "python", "python"), ("B", "candidate", "rust", "python"))
    else:
        side_specs = (("A", "baseline", "rust", "python"), ("B", "candidate", "rust", "rust"))
    for label, role, cli_impl, daemon_impl in side_specs:
        side_stage = "2.4" if stage == "3" and label == "A" else stage
        bundle = make_bundle(root / "bundles" / label, version=bundle_version, stage=side_stage,
                             cli_impl=cli_impl,
                             daemon_impl=daemon_impl,
                             target=("x86_64-pc-windows-gnu" if platform == "windows" else "x86_64-unknown-linux-gnu"),
                             cli_payload=cli_payload)
        if label == "B" and cli_sha_override is not None:
            release_manifest_path = bundle / "release-manifest.json"
            release_doc = json.loads(release_manifest_path.read_text(encoding="utf-8"))
            cli_path = bundle / release_doc["components"]["cli"]["path"]
            marker = cli_sha_override.encode("utf-8")
            cli_path.write_bytes(b"#!/usr/bin/env python3\n# Test CLI identity override\n" + marker + b"\n")
            release_doc["components"]["cli"]["sha256"] = sha256_file(cli_path)
            _write_json(release_manifest_path, release_doc)
            _write_bundle_sums(bundle)
        if label == "B":
            candidate_bundle = bundle
        rel_bundle = bundle.relative_to(root).as_posix()
        cli_rel = f"{rel_bundle}/bin/serialwrap{use_exe}"
        daemon_rel = f"{rel_bundle}/bin/serialwrapd{use_exe}"
        side_rows.append(
            {
                "label": label,
                "role": role,
                "bundle_dir": rel_bundle,
                "release_manifest": frozen_file(f"{rel_bundle}/release-manifest.json"),
                "cli_exe": cli_rel,
                "daemon_exe": daemon_rel,
                "activate_argv": list(LINUX_HW_ACTIVATE) if linux_hardware else [cli_rel, "setup"],
                "deactivate_argv": (list(LINUX_HW_DEACTIVATE) if linux_hardware
                                    else [cli_rel, "setup", "--rollback"]),
            }
        )
    doc["sides"] = side_rows

    if stage == "3":
        assert candidate_bundle is not None
        archive_path = rc_archive(candidate_bundle)
        candidate_manifest = candidate_bundle / "release-manifest.json"
        context = {
            "candidate_round_id": candidate_round_id,
            "rc_tag": "v1.0.0-rc.1",
            "platform": platform,
            "archive_sha256": sha256_file(archive_path),
            "artifact_id": sha256_file(candidate_manifest),
            "required_cases_sha256": required_sha256,
            "run_id": doc["run_id"],
        }
        context_path = _write_json(root / "run-context.json", context)
        from tools.stage3 import candidate_context

        candidate_context.load_run_context(context_path)
        doc["candidate_context"] = {
            "path": context_path.relative_to(root).as_posix(),
            "sha256": sha256_file(context_path),
        }

    if layer == "l1.5":
        doc["suite"] = {"adapter": "l15_functest", "timeout_s": 3600,
                        "selftest_report": frozen_file("reports/bridge-selftest.json"),
                        "testbed_template": None, "realhw_config_template": None, "tier": None, "extra_args": []}
    elif layer == "l2":
        doc["suite"] = {"adapter": "l2_regression", "timeout_s": 7200, "selftest_report": None,
                        "testbed_template": frozen_file("regression/testbed.template.yaml"), "realhw_config_template": None,
                        "tier": None, "extra_args": []}
    else:
        doc["suite"] = {"adapter": "l3_realhw", "timeout_s": 180000, "selftest_report": None,
                        "testbed_template": None, "realhw_config_template": frozen_file("realhw/config.json"),
                        "tier": "p0,p1,remote", "extra_args": []}
    dut_kind = "local-process" if layer == "l1.5" else "hardware"
    dut_transport = "posix-pty" if layer == "l1.5" else "physical-usb-uart"
    boards = [] if layer == "l1.5" else ["TEST0", "TEST1"]
    doc["dut"] = {"kind": dut_kind, "transport": dut_transport, "com_pair": None,
                  "image": None, "image_digest": None, "boards": boards, "reset_argv": [],
                  "fingerprint_argv": [], "expected_fingerprint": {}}
    # 合成授權（R6-01）：選入的必要案例含 destructive 時，以明確的測試用 decision_ref 授權 DUT 內的
    # board，保留完整分母；這只是 fixture 的授權，不代表任何實機授權。
    destructive = _destructive_case_ids(root, doc["case_ids"])
    if layer == "l2" or destructive:
        doc["authorization"] = {
            "allow_destructive": True,
            "decision_ref": f"FAKE-{layer.upper().replace('.', '')}-TEST-AUTH",
            "boards": boards[:1],
        }
    else:
        doc["authorization"] = {"allow_destructive": False, "decision_ref": None, "boards": []}
    # IN-3：Linux 硬體層每塊板一個 by-id 路徑；測試只改 dut.boards 時跟著產生，另行指定 device_paths 者以指定值為準。
    declared_boards = overrides.get("dut.boards", boards)
    device_paths = ([hw_device_path(f"SN{index:04d}") for index in range(len(declared_boards))]
                    if linux_hardware else [])
    doc["release"] = {"timeout_s": 120, "poll_s": 1, "endpoints": [], "device_paths": device_paths,
                      "lock_paths": [], "device_open_probe": layer == "l1.5" or linux_hardware,
                      "accept_unreadable_holders": False}
    # L23-3：L2 與 L3 都要求 explicit endpoint；Windows 的預設值只是佔位字串，實際執行的測試以 override 帶合法路徑。
    if layer == "l1.5":
        doc["endpoint"] = None
    else:
        doc["endpoint"] = LINUX_HW_ENDPOINT if linux_hardware else "explicit-endpoint-placeholder"
    doc["failure_retention"] = "on-demand" if layer == "l3" else None
    for dotted, value in overrides.items():
        _set_dotted(doc, dotted, value)
    out = root / "ab-manifest.json"
    _write_json(out, doc)
    return out


# ---------------------------------------------------------------- Linux 硬體層（L2／L3）的合法 manifest
# T6-2 L2／L3 接線設計 §2.2 GT-2、§2.5 IN-1～IN-8。``write_ab_manifest`` 的 Linux L2／L3 預設只符合 loader
# 檢查的 IN-1～IN-5；還需要板子對照與內嵌 router 的 CLI 時用下面的 builder。Windows 的預設維持舊形狀。
# 板子、序號與路徑全是合成值，不對應任何實機。

# 只是字串：硬體層的替身測試不建立、不連線這個路徑。
LINUX_HW_ENDPOINT = "/tmp/sw-stage3-fake/side.sock"
LINUX_HW_ACTIVATE = ("{cli_exe}", "--socket", "{endpoint}", "daemon", "start")
LINUX_HW_DEACTIVATE = ("{cli_exe}", "--socket", "{endpoint}", "daemon", "stop")
LINUX_HW_BOARDS: tuple[dict[str, str], ...] = (
    {"com": "COM0", "serial": "SN0000", "busid": "1-1"},
    {"com": "COM1", "serial": "SN0001", "busid": "1-2"},
)
# Rust CLI 內嵌 router 的來源路徑（crates/sw-cli/src/assets.rs）；假 repo 放在同一個相對位置。
ROUTER_REPO_PATH = "sw_core/assets/tools/minicom_router.sh"
FAKE_ROUTER = "#!/bin/sh\n# 測試用 router 替身\nexit 0\n".encode("utf-8")
_DOCKER_STUB_PATH = "tools/docker/stage3_stub.py"
_DOCKER_STUB = "# tools/docker 測試替身\n".encode("utf-8")
_HW_TEMPLATE_PATHS = {"l2": "regression/testbed.stage3.yaml", "l3": "realhw/config.stage3.json"}
_HW_TOOL_TREES = {
    "l2": ("tools/stage3", "regression", "realhw"),
    "l3": ("tools/stage3", "realhw", "tools/docker"),
}


def hw_device_path(serial: str) -> str:
    """合成的 by-id 路徑；檔名含 ``_<serial>-if``。"""
    return f"/dev/serial/by-id/usb-Fake_UART_{serial}-if00-port0"


def cli_with_router(router: bytes) -> bytes:
    """回傳逐位元組內嵌 ``router`` 的合成 CLI；本身不做任何事。"""
    return "#!/bin/sh\n# 測試用 CLI 替身\nexit 0\n# --- embedded asset ---\n".encode("utf-8") + router + b"\n"


def write_linux_hardware_manifest(
    root: Path,
    *,
    layer: str = "l2",
    endpoint: str = LINUX_HW_ENDPOINT,
    router: bytes = FAKE_ROUTER,
    template_serials: Mapping[str, str] | None = None,
    **overrides: Any,
) -> Path:
    """建立符合接線設計 IN-1～IN-5 與 GT-2 板子對照的 Linux L2／L3 manifest。

    ``template_serials`` 只改模板裡的 serial（宣告路徑不變），供板子身分反例使用；
    ``overrides`` 最後套用，寫法與 ``write_ab_manifest`` 相同。
    """
    if layer not in _HW_TEMPLATE_PATHS:
        raise ValueError(f"不支援的硬體層級：{layer}")
    root = Path(root)
    serials = dict(template_serials or {})
    boards = [
        {
            "com": board["com"],
            "alias": f"fake-dut-{index}",
            "serial": serials.get(board["com"], board["serial"]),
            "device_by_id": hw_device_path(board["serial"]),
            "busid": board["busid"],
            "platform": "shell",
        }
        for index, board in enumerate(LINUX_HW_BOARDS)
    ]
    template_path = _HW_TEMPLATE_PATHS[layer]
    template: dict[str, Any] = {
        "serialwrap_exe": "serialwrap",
        "bench_lock_path": "~/.local/state/serialwrap/bench.lock",
        "endpoint": endpoint,
        "boards": boards,
    }
    if layer == "l2":
        template.update({"allow_destructive": False, "authorized_boards": [], "timeouts": {"ready_wait_s": 1}})
        text = yaml.safe_dump(template, sort_keys=True, allow_unicode=True)
    else:
        template.update({"human_frontend": "tmux", "timeouts": {}, "longrun": {}, "win_serialwrap_exe": ""})
        text = json.dumps(template, ensure_ascii=False, sort_keys=True)
    for rel, contents in (
        (ROUTER_REPO_PATH, router),
        (_DOCKER_STUB_PATH, _DOCKER_STUB),
        (template_path, text.encode("utf-8")),
    ):
        target = root / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(contents)

    path = write_ab_manifest(root, layer=layer, cli_payload=cli_with_router(router))
    doc = json.loads(path.read_text(encoding="utf-8"))
    coms = [board["com"] for board in boards]
    doc["endpoint"] = endpoint
    for side in doc["sides"]:
        side["activate_argv"] = list(LINUX_HW_ACTIVATE)
        side["deactivate_argv"] = list(LINUX_HW_DEACTIVATE)
    doc["dut"]["boards"] = coms
    if doc["authorization"]["allow_destructive"]:
        doc["authorization"]["boards"] = coms[:1]
    doc["release"]["device_paths"] = [board["device_by_id"] for board in boards]
    doc["release"]["device_open_probe"] = True
    doc["tools"] = [{"path": rel, "tree_sha256": tree_sha256(root / rel)} for rel in _HW_TOOL_TREES[layer]]
    suite_key = "testbed_template" if layer == "l2" else "realhw_config_template"
    doc["suite"][suite_key] = {"path": template_path, "sha256": sha256_file(root / template_path)}
    for dotted, value in overrides.items():
        _set_dotted(doc, dotted, value)
    _write_json(path, doc)
    return path


def make_stub_cli(dir: Path, scenario: Mapping[str, list[dict[str, Any]]], *, name: str = "serialwrap") -> Path:
    """寫入只依 scenario 回應的 stdlib CLI stub，並記錄呼叫與序列位置。"""
    dir = Path(dir)
    dir.mkdir(parents=True, exist_ok=True)
    scenario_path = dir / "stub-scenario.json"
    _write_json(scenario_path, {key: list(value) for key, value in scenario.items()})
    script_path = dir / f"{name}.py"
    script = '''#!/usr/bin/env python3
import json
import sys
from pathlib import Path

root = Path(__file__).resolve().parent
scenario = json.loads((root / "stub-scenario.json").read_text(encoding="utf-8"))
state_path = root / "stub-state.json"
state = json.loads(state_path.read_text(encoding="utf-8")) if state_path.exists() else {}
argv = sys.argv[1:]
with (root / "calls.ndjson").open("a", encoding="utf-8") as fh:
    fh.write(json.dumps({"argv": argv}, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\\n")
global_flags = {"--socket", "--endpoint", "--retries", "--timeout"}
filtered = []
skip = False
for arg in argv:
    if skip:
        skip = False
        continue
    if arg in global_flags:
        skip = True
        continue
    if arg == "-v":
        continue
    filtered.append(arg)
key = " ".join(filtered)
rows = scenario.get(key, [{"rc": 0, "stdout": "{}", "stderr": ""}])
idx = state.get(key, 0)
item = rows[min(idx, len(rows) - 1)] if rows else {"rc": 0, "stdout": "{}", "stderr": ""}
state[key] = idx + 1
state_path.write_text(json.dumps(state, sort_keys=True), encoding="utf-8")
out = item.get("stdout", "")
if not isinstance(out, str):
    out = json.dumps(out, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
err = item.get("stderr", "")
if not isinstance(err, str):
    err = str(err)
sys.stdout.write(out)
sys.stderr.write(err)
sys.exit(int(item.get("rc", 0)))
'''
    script_path.write_text(script, encoding="utf-8", newline="\n")
    if os.name == "nt":
        cmd = dir / f"{name}.cmd"
        cmd.write_text(f'@echo off\r\npy -3 "%~dp0{name}.py" %*\r\n', encoding="utf-8", newline="")
        return cmd
    script_path.chmod(0o755)
    return script_path


def read_calls(dir: Path) -> list[dict[str, Any]]:
    """讀取 CLI stub 所追加的呼叫紀錄。"""
    path = Path(dir) / "calls.ndjson"
    if not path.exists():
        return []
    with path.open("r", encoding="utf-8") as fh:
        return [json.loads(line) for line in fh if line.strip()]


class FakeClock:
    """可同時推進單調與 UTC 時鐘的測試時鐘。"""

    def __init__(
        self,
        start_mono: float = 1000.0,
        start_wall: str = "2026-11-02T00:00:00+00:00",
    ) -> None:
        self._mono = float(start_mono)
        self._wall = datetime.fromisoformat(start_wall)

    def now(self) -> float:
        return self._mono

    def sleep(self, seconds: float) -> None:
        delta = float(seconds)
        self._mono += delta
        self._wall += timedelta(seconds=delta)

    def iso(self) -> str:
        return self._wall.isoformat()


class FakeProbe:
    """依序回傳預設探測值的 ReleaseProbe 替身。"""

    def __init__(
        self,
        *,
        pid_alive: dict[int, list[bool | None]] | None = None,
        descendants: dict[int, list[tuple[int, ...] | None]] | None = None,
        endpoint: dict[str, list[bool | None]] | None = None,
        lock: dict[str, list[bool | None]] | None = None,
        holders: dict[str, list[tuple[tuple[int, ...], int] | None]] | None = None,
        exclusive: dict[str, list[bool | None]] | None = None,
        by_exe: dict[str, list[tuple[int, ...] | None]] | None = None,
        images: dict[int, list[tuple[str, ...] | None]] | None = None,
        scan: dict[str, list[Any]] | None = None,
    ) -> None:
        self._sequences = {
            "pid_alive": pid_alive or {},
            "descendants": descendants or {},
            "endpoint": endpoint or {},
            "lock": lock or {},
            "holders": holders or {},
            "exclusive": exclusive or {},
            "by_exe": by_exe or {},
            "images": images or {},
            "scan": scan or {},
        }
        self._indices: dict[tuple[str, object], int] = {}
        self.calls: list[tuple[str, object]] = []
        # scan_by_exe 每次收到的 not_before，依呼叫順序。
        self.scan_not_before: list[int | None] = []
        # scan_by_exe 每次收到的映像檢查結果（2026-12-23 裁決）；沒傳時為 False。
        self.scan_image_checked: list[object] = []

    def _next(self, method: str, key: object, default: T) -> T:
        self.calls.append((method, key))
        sequence = self._sequences[method].get(key)
        if not sequence:
            return default
        index_key = (method, key)
        index = self._indices.get(index_key, 0)
        self._indices[index_key] = index + 1
        return sequence[min(index, len(sequence) - 1)]

    def pid_alive(self, pid: int) -> bool | None:
        return self._next("pid_alive", pid, False)

    def descendants(self, pid: int) -> tuple[int, ...] | None:
        return self._next("descendants", pid, ())

    def pids_by_exe(self, match_paths: Sequence[str]) -> tuple[int, ...] | None:
        key = match_paths[0] if match_paths else ""
        return self._next("by_exe", key, ())

    def scan_by_exe(self, match_paths: Sequence[str], *, not_before: int | None, image_checked: bool = False) -> Any:
        # 2026-12-01 編排者裁決「5B-1 開工時的兩項」第 3 項：scan 序列直接給 ExeScan（或任意值、None）；
        # 該鍵沒有 scan 序列時由 by_exe 序列導出、excluded 為空，既有以 by_exe 驅動的測試不受影響。
        from tools.stage3.release_check import ExeScan

        key = match_paths[0] if match_paths else ""
        self.scan_not_before.append(not_before)
        self.scan_image_checked.append(image_checked)
        if key in self._sequences["scan"]:
            return self._next("scan", key, None)
        pids = self._next("by_exe", key, ())
        return None if pids is None else ExeScan(pids=pids, excluded=())

    def process_images(self, pid: int) -> tuple[str, ...] | None:
        # T4 裁決 3：停 A 前實測 daemon 映像；預設回空 tuple（沒有額外映像）。
        return self._next("images", pid, ())

    def endpoint_connectable(self, endpoint: str) -> bool | None:
        return self._next("endpoint", endpoint, False)

    def lock_acquirable(self, path: str) -> bool | None:
        return self._next("lock", path, True)

    def device_holders(self, path: str) -> tuple[tuple[int, ...], int] | None:
        return self._next("holders", path, ((), 0))

    def device_exclusive_open(self, path: str) -> bool | None:
        return self._next("exclusive", path, True)


class RecordingRunner:
    """記錄外部命令並依命令分類回傳合成結果。"""

    _VALUE_FLAGS = {
        "--selector", "--cmd", "--cmd-id", "--cmd-timeout", "--instance", "--report-dir",
        "--seed", "--side", "--round", "--source", "--reason", "--a", "--b", "--out",
        "--tier", "--mode", "--dut-mode", "--selftest-report", "--endpoint", "--socket",
        "--case-dir", "--acceptance", "--platform", "-C",
    }

    def __init__(self, script: Mapping[str, list[dict[str, Any]]] | None = None) -> None:
        self.script = {key: list(value) for key, value in (script or {}).items()}
        self.calls: list[dict[str, Any]] = []
        self._positions: dict[str, int] = {}
        self._effects: list[tuple[str, Callable[[list[str], Mapping[str, str]], None]]] = []
        self._raises: list[tuple[str, BaseException]] = []

    @staticmethod
    def _basename(value: str) -> str:
        """不依目前 host 分隔符切出 POSIX 或 Windows 路徑的檔名。"""
        return re.split(r"[\\/]", str(value))[-1]

    @staticmethod
    def _program_index(argv: Sequence[str]) -> int:
        first = re.split(r"[\\/]", str(argv[0]))[-1] if argv else ""
        if len(argv) > 1 and re.fullmatch(r"(?:python[0-9.]*|py)(?:\.exe)?", first, re.IGNORECASE):
            return 1
        return 0

    @classmethod
    def _classify(cls, argv: Sequence[str]) -> tuple[str, str]:
        if not argv:
            return "other", ""
        index = cls._program_index(argv)
        program = cls._basename(argv[index]).casefold()
        if program == "-m" and index + 1 < len(argv):
            kind = argv[index + 1]
            index += 2
        else:
            base = program.removesuffix(".exe")
            if base == "serialwrap":
                kind = "cli"
            elif base in {"schtasks", "systemctl", "git", "docker", "testpilot"}:
                kind = base
            elif base == "runner.py":
                kind = "functest"
            elif base == "python" or base.startswith("python") or base == "py":
                kind = "other"
            else:
                kind = "other"
            index += 1

        words: list[str] = []
        skip_value = False
        for token in argv[index:]:
            if skip_value:
                skip_value = False
                continue
            if token in cls._VALUE_FLAGS:
                skip_value = True
                continue
            if token.startswith("-"):
                continue
            if "/" in token or "\\" in token:
                continue
            words.append(token)
            if len(words) == 2:
                break
        return kind, " ".join(words)

    def raise_on(self, prefix: str, exc: BaseException) -> None:
        self._raises.append((prefix, exc))

    def on(self, prefix: str, effect: Callable[[list[str], Mapping[str, str]], None]) -> None:
        self._effects.append((prefix, effect))

    def __call__(
        self,
        argv: Sequence[str],
        *,
        env: Mapping[str, str] | None = None,
        timeout: float | None = None,
        cwd: Path | None = None,
        bytes_output: bool = False,
    ) -> CmdResult:
        call_argv = list(argv)
        call_env = dict(env or {})
        kind, sub = self._classify(call_argv)
        key = f"{kind}:{sub}"
        call = {
            "kind": kind,
            "sub": sub,
            "argv": call_argv,
            "env": call_env,
            "side": call_env.get("SW_STAGE3_SIDE"),
            "round": call_env.get("SW_STAGE3_ROUND"),
            "timeout": timeout,
            "cwd": cwd,
            "bytes_output": bytes_output,
        }
        self.calls.append(call)
        for prefix, exc in self._raises:
            if key.startswith(prefix):
                raise exc
        for prefix, effect in self._effects:
            if key.startswith(prefix):
                effect(call_argv, call_env)

        script_key = key if key in self.script else None
        if script_key is None:
            result = {"rc": 0, "stdout": "{}", "stderr": ""}
            position = 0
        else:
            sequence = self.script[script_key]
            position = self._positions.get(script_key, 0)
            result = sequence[min(position, len(sequence) - 1)] if sequence else {"rc": 0, "stdout": "{}", "stderr": ""}
            self._positions[script_key] = position + 1
        stdout = result.get("stdout", "")
        stderr = result.get("stderr", "")
        if bytes_output:
            stdout = stdout if isinstance(stdout, bytes) else str(stdout).encode("utf-8")
            stderr = stderr if isinstance(stderr, bytes) else str(stderr).encode("utf-8")
        else:
            stdout = str(stdout)
            stderr = str(stderr)
        return CmdResult(
            rc=int(result.get("rc", 0)),
            stdout=stdout,
            stderr=stderr,
            elapsed_s=float(result.get("elapsed_s", 0.0)),
            timed_out=bool(result.get("timed_out", False)),
        )

    def spawn(self, argv: Sequence[str], *, env: Mapping[str, str] | None = None, cwd: Path | None = None) -> "FakeProc":
        return FakeProc(argv, env=env, cwd=cwd)


class FakeProc:
    """提供可控制狀態的程序句柄替身。"""

    _next_pid = 10000

    def __init__(self, argv: Sequence[str], *, env: Mapping[str, str] | None = None, cwd: Path | None = None) -> None:
        self.argv = tuple(argv)
        self.env = dict(env or {})
        self.cwd = cwd
        self.pid = FakeProc._next_pid
        FakeProc._next_pid += 1
        self._returncode: int | None = None

    def poll(self) -> int | None:
        return self._returncode

    def terminate(self) -> None:
        self._returncode = -15

    def kill(self) -> None:
        self._returncode = -9

    def wait(self, timeout: float | None = None) -> int:
        if self._returncode is None:
            self._returncode = 0
        return self._returncode
