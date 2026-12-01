#!/usr/bin/env python3
"""計算 com0com 元件摘要，與 Rust `com0com_component_sha256` 使用相同位元組格式。"""
from __future__ import annotations

import argparse
import hashlib
from pathlib import Path, PurePosixPath
from typing import Iterable


def digest_records(component_path: str, files: Iterable[tuple[str, bytes]]) -> str:
    """依相對路徑排序，串接元件路徑、檔案路徑、NUL 與內容後計算 SHA-256。"""
    digest = hashlib.sha256()
    prefix = component_path.encode("utf-8")
    for relative, body in sorted(files, key=lambda item: item[0].encode("utf-8")):
        digest.update(prefix)
        digest.update(relative.encode("utf-8"))
        digest.update(b"\0")
        digest.update(body)
    return digest.hexdigest()


def com0com_component_sha256(manifest_dir: Path, component_path: str = "optional/com0com/") -> str:
    """計算 bundle 內元件目錄摘要；空目錄、連結或無法讀取時拒絕。"""
    relative = PurePosixPath(component_path.rstrip("/"))
    if relative.is_absolute() or not relative.parts or any(part in {"", ".", ".."} for part in relative.parts):
        raise ValueError(f"com0com 元件路徑不安全：{component_path!r}")
    component_root = manifest_dir.joinpath(*relative.parts)
    if component_root.is_symlink() or not component_root.is_dir():
        raise ValueError(f"找不到一般目錄 com0com 元件：{component_root}")
    records: list[tuple[str, bytes]] = []
    for path in component_root.rglob("*"):
        if path.is_symlink():
            raise ValueError(f"com0com 元件不得含 symlink：{path}")
        if path.is_file():
            records.append((path.relative_to(component_root).as_posix(), path.read_bytes()))
    if not records:
        raise ValueError(f"com0com 元件目錄為空：{component_root}")
    return digest_records(component_path, records)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest_dir", type=Path)
    parser.add_argument("component_path", nargs="?", default="optional/com0com/")
    args = parser.parse_args()
    print(com0com_component_sha256(args.manifest_dir, args.component_path))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
