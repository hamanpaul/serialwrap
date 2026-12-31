"""發布流程測試用的 release-manifest.json：內容一律由正式建包程式產生，不手寫欄位（issue 414）。

手寫的假 manifest 曾多出正式安裝包不會有的欄位，讀取該欄位的程式因此測試全綠、實際發布時失敗。
要測拒收時，先取得這裡的輸出再改壞。
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import sys
from pathlib import Path
from typing import Any
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts" / "rust"))

CREATED_AT = "2026-12-28T00:00:00Z"
CREATED_EPOCH = "1798416000"
CONTRACT_REVISION = "c" * 40
PYTHON_VERSION = "3.12.3"


def _sha(label: str) -> str:
    """不影響發布流程的檔案只需要一個合法摘要。"""
    return hashlib.sha256(label.encode("utf-8")).hexdigest()


def windows_manifest(
    version_dir: Path, *, version: str, revision: str, source: Path = ROOT, com0com: bool = False,
    stage: str = "2",
) -> dict[str, Any]:
    """`mkbundle_windows.py` 對 `version_dir` 的輸出（預設 Stage 2）；`source` 只決定讀哪一份 `tools/share/provider.json`。"""
    import mkbundle_windows as builder

    binaries = version_dir / "bin"
    component = (
        builder._com0com_manifest_record(version_dir, version_dir / "optional" / "com0com", binaries / "sw-com0com-helper.exe")
        if com0com else None
    )
    return builder.build_stage_manifest(
        version=version, stage=stage, created_at=CREATED_AT, target=builder.TARGET, git_revision=revision,
        contract_revision=CONTRACT_REVISION, cli_sha=builder.sha256_file(binaries / "serialwrap.exe"),
        daemon_launcher_sha=builder.sha256_file(binaries / "serialwrapd.exe"),
        fingerprint=builder.rust_daemon_fingerprint(binaries / "serialwrapd.exe"),
        runtime_sha=_sha("runtime"), py_version=PYTHON_VERSION, package_tree=_sha("package"), skill_sha=_sha("skill"),
        skill_windows_sha=_sha("skill-windows"), profiles_tree=_sha("profiles"), supervisor_sha=_sha("supervisor"),
        task_xml_template_sha=_sha("task-xml"), com0com=component, share=builder._share_manifest_record(version_dir, source),
    )


def linux_manifest(version_dir: Path, *, version: str, revision: str, stage: str = "2") -> dict[str, Any]:
    """執行 `mkbundle.sh` 內產生 manifest 的那段 Python（正式候選，預設 Stage 2）並讀回結果。"""
    import mkbundle_windows as builder

    shell = (ROOT / "scripts" / "rust" / "mkbundle.sh").read_text(encoding="utf-8")
    found = re.findall(r'"\$CODE_FINGERPRINT" "\$STAGE" "\$DEV" <<\'PY\'\n(.*?)\nPY\n', shell, re.S)
    assert len(found) == 1, "找不到 mkbundle.sh 產生 manifest 的程式"
    binaries, out = version_dir / "bin", version_dir / "release-manifest.json"
    daemon_sha = builder.sha256_file(binaries / "serialwrapd")
    argv = [
        "-", str(out), version, "x86_64-unknown-linux-gnu", revision, CONTRACT_REVISION,
        "serialwrap", builder.sha256_file(binaries / "serialwrap"), _sha("package"), PYTHON_VERSION, daemon_sha,
        _sha("runtime"), _sha("skill"), _sha("skill-windows"), _sha("profiles"), _sha("supervisor"),
        _sha("task-xml"), "", "", "", "", daemon_sha[:12], stage, "0",
    ]
    env = {
        "BUNDLE_CREATED_EPOCH": CREATED_EPOCH, "SHARE_HELPER": "bin/serialwrap-share-client",
        "SHARE_SHA": builder.sha256_file(binaries / "serialwrap-share-client"),
    }
    with mock.patch.object(sys, "argv", argv), mock.patch.dict(os.environ, env):
        exec(compile(found[0], "mkbundle.sh", "exec"), {"__name__": "__main__"})
    return json.loads(out.read_text(encoding="utf-8"))
