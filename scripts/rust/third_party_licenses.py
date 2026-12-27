#!/usr/bin/env python3
"""安裝包的第三方授權清單（v053 裁決 M7）。

清單逐一列出出貨執行檔實際連結的 Rust 套件、版本、授權與授權全文，提交在 ``packaging/third-party/``，建包時放進
版本根的 ``THIRD-PARTY-LICENSES.txt``。套件集合由 ``cargo tree --locked`` 依出貨執行檔與平台展開（不含只在建置、測試
使用的套件與程序巨集），版本與校驗碼取自 ``Cargo.lock``，授權全文取自各套件的原始碼；相同輸入必得相同位元組。

子命令::

    third_party_licenses.py generate                     # 相依有變動時執行，連同 Cargo.lock 一起提交
    third_party_licenses.py check --platform linux       # 重新產生並逐位元組比對；建包與測試使用
    third_party_licenses.py check --platform windows --lock-only
                                                         # 沒有 cargo 的主機：只核對清單對應目前的 Cargo.lock

``check`` 不符時 exit 1，建包隨之失敗。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
DIRECTORY = Path("packaging/third-party")
# 平台 →（cargo target，出貨執行檔所屬的 workspace 套件 → (檔名, 正式建置額外 feature 參數)）。Windows 兩種工具鏈都展開，取聯集。
PLATFORMS = {
    "linux": (
        ("x86_64-unknown-linux-gnu",),
        {
            "sw-cli": ("serialwrap", ()),
            "sw-daemon": ("serialwrapd", ()),
            "sw-share": ("serialwrap-share-client", ()),
        },
    ),
    "windows": (
        ("x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc"),
        {
            "sw-cli": ("serialwrap.exe", ()),
            "sw-daemon": ("serialwrapd.exe", ()),
            "sw-com0com-helper": ("sw-com0com-helper.exe", ()),
            "sw-share": ("serialwrap-share.exe", ()),
        },
    ),
}
LICENSE_NAME = re.compile(r"licen[cs]e|^copying|^copyright|^notice|^unlicense", re.IGNORECASE)
MIN_FULL_TEXT = 500
SOURCE_SUFFIXES = {".rs", ".toml", ".py", ".sh"}
TREE_LINE = re.compile(r"(?P<depth>\d+)(?P<name>[A-Za-z_][\w-]*) v(?P<version>\S+)(?: \(.*\))?")
DIGEST_LABEL = "Cargo.lock 外部套件摘要（SHA-256）："


class LicenseError(Exception):
    pass


def committed_path(repo: Path, platform: str) -> Path:
    return repo / DIRECTORY / f"THIRD-PARTY-LICENSES-{platform}.txt"


VENDOR = Path("vendor")


def vendored_packages(repo: Path) -> dict[tuple[str, str], dict]:
    """``vendor/<名稱>/`` 的第三方副本（v053 執行檔瘦身 R1）→ ``vendor/<名稱>.upstream.json`` 的登記。

    副本以 ``[patch.crates-io]`` 取代 registry 的同版套件，``Cargo.lock`` 因此沒有它的 ``source`` 與 ``checksum``；
    授權清單照列，來源註明是副本，校驗碼取上游 .crate 的 SHA-256（登記檔的 ``crate_sha256``）。
    """
    found: dict[tuple[str, str], dict] = {}
    for registry in sorted((repo / VENDOR).glob("*.upstream.json")):
        entry = json.loads(registry.read_text(encoding="utf-8"))
        found[(entry["package"], entry["version"])] = entry
    return found


def locked_packages(repo: Path) -> dict[tuple[str, str], dict]:
    """``Cargo.lock`` 的外部套件；工作區自己的套件沒有 ``source``。vendor 副本也算外部套件。"""
    lock = tomllib.loads((repo / "Cargo.lock").read_text(encoding="utf-8"))
    vendored = vendored_packages(repo)
    packages: dict[tuple[str, str], dict] = {}
    for entry in lock["package"]:
        key = entry["name"], entry["version"]
        if "source" in entry:
            packages[key] = entry
        elif key in vendored:
            packages[key] = {**entry, "source": f"vendor+{vendored[key]['directory']}", "checksum": vendored[key]["crate_sha256"],
                             "vendored": vendored[key]}
    return packages


def lock_digest(repo: Path) -> str:
    lines = [f"{name} {version} {entry['source']} {entry.get('checksum', '-')}\n"
             for (name, version), entry in sorted(locked_packages(repo).items())]
    return hashlib.sha256("".join(lines).encode()).hexdigest()


def _cargo(repo: Path, *args: str) -> str:
    done = subprocess.run(["cargo", *args], cwd=repo, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if done.returncode != 0:
        raise LicenseError(f"cargo {args[0]} 失敗：{done.stderr.decode('utf-8', 'replace').strip()}")
    return done.stdout.decode("utf-8")


def linked_packages(repo: Path, platform: str) -> dict[tuple[str, str], set[str]]:
    """連結進出貨執行檔的外部套件 → 用到它的執行檔。

    依每個 (target, 出貨執行檔) 以正式建置的 feature 分開執行 ``cargo tree``，再合併歸屬（G8），
    避免 cargo 把多支執行檔的 feature 取聯集而錯標給未啟用該 feature 的執行檔。
    """
    targets, binaries = PLATFORMS[platform]
    external = locked_packages(repo)
    linked: dict[tuple[str, str], set[str]] = {}
    for target in targets:
        for crate, (binary_name, feature_args) in binaries.items():
            tree = _cargo(
                repo, "tree", "--locked", "--target", target, "-p", crate, *feature_args,
                "--edges", "normal,no-proc-macro", "--prefix", "depth", "--no-dedupe", "--format", "{p}",
            )
            seen_root = False
            for line in filter(None, tree.splitlines()):
                match = TREE_LINE.fullmatch(line)
                if match is None:
                    raise LicenseError(f"看不懂 cargo tree 的輸出：{line!r}")
                if match["depth"] == "0":
                    if match["name"] != crate:
                        raise LicenseError(f"cargo tree 根節點為 {match['name']!r}，預期 {crate!r}")
                    seen_root = True
                    continue
                if not seen_root:
                    raise LicenseError(f"cargo tree 缺少根節點 {crate}")
                key = match["name"], match["version"]
                if key in external:
                    linked.setdefault(key, set()).add(binary_name)
                elif not (repo / "crates" / match["name"] / "Cargo.toml").is_file():
                    raise LicenseError(f"{key[0]} {key[1]} 不在 Cargo.lock 的外部套件，也不是本 repo 的套件")
            if not seen_root:
                raise LicenseError(f"cargo tree 未輸出根套件 {crate}")
    if not linked:
        raise LicenseError("沒有任何外部套件，cargo tree 的輸出不可信")
    return linked


def _license_texts(directory: Path) -> list[tuple[str, str]]:
    """套件原始碼內全部授權檔（相對路徑，正規化行尾後的全文）。"""
    texts = []
    for path in sorted(directory.rglob("*")):
        if not (path.is_file() and LICENSE_NAME.search(path.name)) or path.suffix.lower() in SOURCE_SUFFIXES:
            continue
        text = path.read_bytes().decode("utf-8-sig").replace("\r\n", "\n").strip("\n")
        if text.strip():
            texts.append((path.relative_to(directory).as_posix(), text))
    return texts


SUPPLIED = DIRECTORY / "supplied"


def _supplied_texts(repo: Path, key: tuple[str, str], package: dict, checksum: str | None) -> tuple[list[tuple[str, str]], str]:
    """發行檔沒附授權全文的套件：改用人工取回並登記來源的上游授權檔；回傳（全文、清單上的備註）。

    登記檔 ``supplied/<名稱>-<版本>/SOURCE.json`` 必須對應同一個 .crate 與它自己記錄的 commit，檔案摘要也要相符。
    """
    directory = repo / SUPPLIED / f"{key[0]}-{key[1]}"
    try:
        entry = json.loads((directory / "SOURCE.json").read_text(encoding="utf-8"))
    except FileNotFoundError:
        return [], ""
    try:
        packed = json.loads((Path(package["manifest_path"]).parent / ".cargo_vcs_info.json").read_text(encoding="utf-8"))
        commit = packed["git"]["sha1"]
    except (OSError, ValueError, KeyError):
        commit = None
    if (entry["package"], entry["version"], entry["crate_sha256"], entry["commit"]) != (*key, checksum, commit):
        raise LicenseError(f"{key[0]} {key[1]} 的補充授權檔登記與實際套件不符：{directory}")
    texts = []
    for name, digest in sorted(entry["files"].items()):
        raw = (directory / name).read_bytes()
        if hashlib.sha256(raw).hexdigest() != digest:
            raise LicenseError(f"{key[0]} {key[1]} 的補充授權檔 {name} 摘要不符")
        texts.append((name, raw.decode("utf-8").replace("\r\n", "\n").strip("\n")))
    return texts, f"發行檔未附授權全文，取自 {entry['repository']} 的 commit {entry['commit']}"


def render(repo: Path, platform: str) -> str:
    linked = linked_packages(repo, platform)
    locked = locked_packages(repo)
    metadata = {}
    for target in PLATFORMS[platform][0]:
        resolved = json.loads(_cargo(repo, "metadata", "--locked", "--format-version", "1", "--filter-platform", target))
        metadata.update({(p["name"], p["version"]): p for p in resolved["packages"]
                         if p["source"] or (p["name"], p["version"]) in locked})

    ids: dict[str, str] = {}
    entries = []
    for key in sorted(linked):
        package = metadata[key]
        texts, note = _license_texts(Path(package["manifest_path"]).parent), ""
        if not texts:
            texts, note = _supplied_texts(repo, key, package, locked[key].get("checksum"))
        # 有些套件另附一行「請見別的檔案」的說明，不能算全文。
        if not package["license"] or not any(len(text) >= MIN_FULL_TEXT for _, text in texts):
            raise LicenseError(f"{key[0]} {key[1]} 缺少授權欄位或授權全文，請人工確認後再納入")
        references = [f"[{ids.setdefault(text, f'L{len(ids) + 1:02d}')}] {name}" for name, text in texts]
        vendored = locked[key].get("vendored")
        lines = [
            f"{key[0]} {key[1]}",
            f"  授權：{package['license']}",
            f"  來源：{'https://github.com/rust-lang/crates.io-index' if vendored else locked[key]['source'].removeprefix('registry+')}",
            f"  校驗碼：{locked[key].get('checksum', '無')}",
        ]
        if vendored:
            lines.append(f"  備註：本 repo 的副本（{vendored['directory']}），與 crates.io 的 {key[0]} {key[1]} 逐檔相同，"
                         "只有 Cargo.toml 的特徵清單不同；校驗碼為上游 .crate 的 SHA-256")
        if note:
            lines.append(f"  備註：{note}")
        lines += [
            f"  用於：{'、'.join(sorted(linked[key]))}",
            f"  授權全文：{'、'.join(references)}",
        ]
        entries.append("\n".join(lines))
    apache = next((f"[{number}]" for text, number in ids.items()
                   if re.match(r"\s*Apache License\s+Version 2\.0, January 2004", text)
                   and "END OF TERMS AND CONDITIONS" in text), None)
    if apache is None:
        raise LicenseError("清單內沒有 Apache-2.0 全文，Rust 標準函式庫一節無從引用")
    toolchain = re.search(r'^channel = "([^"]+)"', (repo / "rust-toolchain.toml").read_text(encoding="utf-8"), re.M)
    bodies = [f"---------------- [{number}] ----------------\n{text}" for text, number in ids.items()]
    return "\n\n".join([
        f"serialwrap 第三方授權清單（{platform}）",
        "本安裝包的執行檔靜態連結了下列 Rust 套件。每個套件列出版本、授權、來源與相依於它的執行檔；\n"
        "授權全文集中在檔案後半，以編號引用，內容相同者只收一份。",
        "由 scripts/rust/third_party_licenses.py 依 Cargo.lock 產生，請勿手動修改。\n"
        f"{DIGEST_LABEL}{lock_digest(repo)}",
        f"================ 套件（{len(entries)}）================",
        *entries,
        "================ Rust 標準函式庫 ================",
        f"執行檔另外包含 Rust {toolchain[1]} 的標準函式庫（The Rust Project Contributors，https://github.com/rust-lang/rust）。\n"
        f"授權：MIT OR Apache-2.0；Apache-2.0 全文見 {apache}。",
        "================ 授權全文 ================",
        *bodies,
    ]) + "\n"


def check(repo: Path, platform: str, lock_only: bool = False, path: Path | None = None) -> None:
    path = path or committed_path(repo, platform)
    remedy = "請執行 python3 scripts/rust/third_party_licenses.py generate 並提交結果"
    try:
        found = path.read_bytes().decode("utf-8")
    except FileNotFoundError:
        raise LicenseError(f"缺少授權清單 {path.name}；{remedy}") from None
    if f"{DIGEST_LABEL}{lock_digest(repo)}\n" not in found:
        raise LicenseError(f"{path.name} 不是由目前的 Cargo.lock 產生；{remedy}")
    if not lock_only and found != render(repo, platform):
        raise LicenseError(f"{path.name} 與實際連結的套件或授權全文不符；{remedy}")


def main(argv: list[str] | None = None) -> int:
    # Windows 建置機的 stdout 可能是 cp1252，印中文會失敗。
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description="安裝包的第三方授權清單")
    parser.add_argument("--repo", type=Path, default=REPO_ROOT)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("generate")
    checking = commands.add_parser("check")
    checking.add_argument("--platform", choices=sorted(PLATFORMS), required=True)
    checking.add_argument("--lock-only", action="store_true")
    args = parser.parse_args(argv)
    try:
        if args.command == "check":
            check(args.repo, args.platform, args.lock_only)
        else:
            for platform in PLATFORMS:
                path = committed_path(args.repo, platform)
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(render(args.repo, platform).encode("utf-8"))
    except LicenseError as error:
        print(f"third_party_licenses.py: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
