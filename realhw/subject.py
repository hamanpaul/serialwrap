"""受測物身分：這一輪連到的 daemon 是哪一種實作、哪一版、哪一份程式碼（v0.5.3 裁決 C8；C7 共用候選的讀法）。

實作由執行中行程的映像與安裝內的 release manifest 判定（``tools.stage3.daemon_identity``，全 repo 唯一一份分類規則），
不採信宣告。量不出來就寫 ``unknown`` 與原因。設定有 ``candidate_bundle``（候選安裝包目錄）時，實作、版本、程式碼指紋、
執行檔雜湊四項都要與候選相同，否則整場不跑；任一邊量不到也算不同。
"""
from __future__ import annotations

import dataclasses
import json
import os
import sys
from collections.abc import Mapping
from pathlib import Path
from typing import Any

from . import deployed_content, harness

UNKNOWN = "unknown"
_MANIFEST = "release-manifest.json"


class CandidateError(Exception):
    """候選安裝包不可用；``args[0]`` 是可以直接寫進報告的說明（不含路徑）。"""


@dataclasses.dataclass(frozen=True)
class Candidate:
    """候選安裝包宣告的 daemon。``sha256`` 是實際執行檔（Rust 為 launcher）的雜湊。"""

    root: Path
    implementation: str | None
    version: str | None
    code_fingerprint: str | None
    sha256: str | None
    launcher: Path | None


def _text(value: Any) -> str | None:
    return value if isinstance(value, str) and value else None


def _manifest(root: Path | None) -> dict[str, Any] | None:
    if root is None:
        return None
    try:
        document = json.loads((root / _MANIFEST).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return document if isinstance(document, dict) else None


def load_candidate(root: Path) -> Candidate:
    """讀候選安裝包的 manifest。舊 manifest 沒有 ``code_fingerprint`` 時，Rust 取 launcher 雜湊前 12 位（同定義）。"""
    try:
        daemon = (_manifest(root) or {})["components"]["daemon"]
        implementation = _text(daemon.get("implementation"))
        launcher = daemon.get("launcher") or {}
        image = launcher if implementation == "rust" else daemon.get("runtime") or launcher
        sha256, relative = _text(image.get("sha256")), _text(launcher.get("path"))
        fingerprint = _text(daemon.get("code_fingerprint"))
        version = _text(daemon.get("version"))
    except (KeyError, TypeError, AttributeError):
        raise CandidateError(f"候選安裝包的 {_MANIFEST} 讀不到或格式不符") from None
    if fingerprint is None and implementation == "rust" and sha256:
        fingerprint = sha256[:12]
    return Candidate(root, implementation, version, fingerprint, sha256, root / relative if relative else None)


def candidate_root(cfg: Mapping[str, Any]) -> Path | None:
    """設定指定的候選安裝包目錄；沒設回 None。"""
    value = str(cfg.get("candidate_bundle") or "").strip()
    return Path(os.path.expanduser(value)) if value else None


def describe(status: Any, live: Mapping[str, Any] | None, install: Path | None) -> dict[str, Any]:
    """受測 daemon 的身分。``status`` 為 ``daemon status`` 回應，``live`` 為 ``deployed_content.live_daemon`` 的量測。"""
    repo_root = str(Path(__file__).resolve().parent.parent)
    if repo_root not in sys.path:
        sys.path.insert(0, repo_root)
    from tools.stage3.daemon_identity import classify

    status = status if isinstance(status, Mapping) else {}
    implementation, reason = classify(live, _manifest(install), str(install) if install else None)
    subject: dict[str, Any] = {
        "implementation": implementation or UNKNOWN,
        "version": _text(status.get("version")) or UNKNOWN,
        "code_fingerprint": _text(status.get("code_fingerprint")) or UNKNOWN,
        "image_sha256": (live or {}).get("image_sha256"),
    }
    if implementation is None:
        subject["reason"] = reason
    return subject


def mismatches(subject: Mapping[str, Any], candidate: Candidate) -> list[str]:
    """與候選不同的項目；候選沒宣告或受測物量不到都算不同。"""
    pairs = (("實作", "implementation", candidate.implementation), ("版本", "version", candidate.version),
             ("程式碼指紋", "code_fingerprint", candidate.code_fingerprint),
             ("執行檔雜湊", "image_sha256", candidate.sha256))
    return [f"{label} 候選為 {expected or UNKNOWN}、受測為 {subject.get(key) or UNKNOWN}"
            for label, key, expected in pairs if expected is None or subject.get(key) != expected]


def inspect(cfg: Mapping[str, Any], exe: str, status: Any) -> tuple[dict[str, Any], list[str], dict[str, Any] | None]:
    """量測受測 daemon 並與 ``candidate_bundle`` 比對；回傳（身分, 拒跑理由, live 量測）。沒設候選時不會拒跑。"""
    install = deployed_content.install_dir(Path(exe))
    pid = harness.status_pid(status)
    live = deployed_content.live_daemon(pid, install) if pid is not None else None
    subject = describe(status, live, install)
    root = candidate_root(cfg)
    if root is None:
        return subject, [], live
    try:
        differences = mismatches(subject, load_candidate(root))
    except CandidateError as exc:
        return subject, [str(exc.args[0])], live
    if not differences:
        return subject, [], live
    return subject, ["受測 daemon 不是指定的候選：" + "；".join(differences)], live
