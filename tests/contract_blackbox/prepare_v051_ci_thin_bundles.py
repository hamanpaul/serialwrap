#!/usr/bin/env python3
"""準備並核對 ci-thin 更新黑箱使用的 0.4.1／目前版 bundle。"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
OLD_VERSION = "0.4.1"
DAEMON_PROBE = ROOT / "scripts" / "rust" / "probe_daemon_version.py"


def cargo_target_dir() -> Path:
    """取得核准的 Cargo／artifact 根目錄。"""
    value = os.environ.get("CARGO_TARGET_DIR")
    return Path(value).resolve() if value else (ROOT / "target").resolve()


def _inside(path: Path, root: Path) -> bool:
    try:
        path.relative_to(root)
        return True
    except ValueError:
        return False


def _sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _source_fingerprints() -> dict[str, str]:
    """回報建置器、隔離入口與正式更新測試的執行時雜湊。"""
    paths = (
        Path(__file__).resolve(),
        ROOT / "scripts" / "rust" / "blackbox_sandbox.sh",
        ROOT / "tests" / "contract_blackbox" / "bb_l15.py",
        ROOT / "tests" / "contract_blackbox" / "test_cli_mgmt_update.py",
        ROOT / "tests" / "contract_blackbox" / "test_v051_ci_thin_bundle_pairing.py",
    )
    return {path.relative_to(ROOT).as_posix(): _sha256_file(path) for path in paths}


def _run(command: list[str], *, cwd: Path, env: dict[str, str], timeout: int = 900) -> str:
    result = subprocess.run(
        command,
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"命令失敗（rc={result.returncode}）：{command!r}\n"
            f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )
    return result.stdout


def verify_bundle(bundle: Path, expected_version: str, *, target_dir: Path | None = None) -> dict[str, Any]:
    """核對 bundle manifest、CLI 與實際啟動 daemon 的 RPC 版本。"""
    target = (target_dir or cargo_target_dir()).resolve()
    bundle = bundle.resolve(strict=True)
    repo = ROOT.resolve()
    if not (_inside(bundle, repo) or _inside(bundle, target)):
        raise AssertionError(f"bundle 必須位於本 worktree 或 CARGO_TARGET_DIR：{bundle}")

    current_release_path = bundle / "bin" / "current-release.json"
    current_release_version: str | None = None
    if current_release_path.is_file():
        try:
            current_release = json.loads(current_release_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            raise AssertionError(f"current-release.json 不可讀：{current_release_path}: {exc}") from exc
        current_release_version = (
            current_release.get("bundle_version") if isinstance(current_release, dict) else None
        )
        if not isinstance(current_release_version, str) or not current_release_version:
            raise AssertionError(f"current-release.json 缺少 bundle_version：{current_release_path}")
        if current_release_version != expected_version:
            raise AssertionError(
                f"current-release 版本應為 {expected_version}，實際為 {current_release_version}："
                f"{current_release_path}"
            )

    version_root = bundle / "versions" / expected_version
    manifest_path = version_root / "release-manifest.json"
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise AssertionError(f"bundle manifest 不可讀：{manifest_path}: {exc}") from exc

    components = manifest.get("components") if isinstance(manifest, dict) else None
    cli_component = components.get("cli") if isinstance(components, dict) else None
    daemon_component = components.get("daemon") if isinstance(components, dict) else None
    pairing = manifest.get("pairing") if isinstance(manifest, dict) else None
    expected_fields = {
        "bundle_version": manifest.get("bundle_version") if isinstance(manifest, dict) else None,
        "components.cli.version": cli_component.get("version") if isinstance(cli_component, dict) else None,
        "components.daemon.version": daemon_component.get("version") if isinstance(daemon_component, dict) else None,
        "pairing.cli_version": pairing.get("cli_version") if isinstance(pairing, dict) else None,
        "pairing.daemon_version": pairing.get("daemon_version") if isinstance(pairing, dict) else None,
    }
    mismatches = {key: value for key, value in expected_fields.items() if value != expected_version}
    if mismatches:
        raise AssertionError(f"bundle manifest 版本未配對，預期 {expected_version}：{mismatches}")
    if not isinstance(pairing, dict) or pairing.get("rule") != "exact":
        raise AssertionError(f"bundle manifest pairing.rule 必須為 exact：{pairing!r}")

    cli = bundle / "bin" / "serialwrap"
    daemon = version_root / "bin" / "serialwrapd"
    for executable in (cli, daemon):
        if not executable.is_file() or not os.access(executable, os.X_OK):
            raise AssertionError(f"bundle 缺少可執行檔：{executable}")

    cli_result = subprocess.run([str(cli), "--version"], capture_output=True, text=True, check=False)
    cli_line = cli_result.stdout.strip().splitlines()[0] if cli_result.stdout.strip() else ""
    if cli_result.returncode != 0 or not (
        cli_line == f"serialwrap {expected_version}" or cli_line.startswith(f"serialwrap {expected_version} ")
    ):
        raise AssertionError(
            f"bundle CLI 版本不符，預期 {expected_version}：rc={cli_result.returncode}, "
            f"stdout={cli_result.stdout!r}, stderr={cli_result.stderr!r}"
        )

    # probe 使用 bundle 中的 daemon 與 CLI，測試 harness 為拋棄式；清掉外層 SERIALWRAP_*，
    # 避免連到安裝中的 daemon 或讀取主機設定／狀態。
    probe_env = dict(os.environ)
    for key in tuple(probe_env):
        if key.startswith("SERIALWRAP_"):
            probe_env.pop(key, None)
    probe_env["PYTHONDONTWRITEBYTECODE"] = "1"
    with tempfile.TemporaryDirectory(prefix="sw-v051-probe-home-") as home:
        probe_env["HOME"] = home
        probe_env["XDG_CONFIG_HOME"] = str(Path(home) / "config")
        probe_env["XDG_STATE_HOME"] = str(Path(home) / "state")
        probe = subprocess.run(
            [sys.executable, str(DAEMON_PROBE), "--daemon", str(daemon), "--cli", str(cli)],
            cwd=ROOT,
            env=probe_env,
            capture_output=True,
            text=True,
            timeout=90,
            check=False,
        )
    daemon_version = probe.stdout.strip()
    if probe.returncode != 0 or daemon_version != expected_version:
        raise AssertionError(
            f"bundle daemon RPC 版本不符，預期 {expected_version}：rc={probe.returncode}, "
            f"stdout={probe.stdout!r}, stderr={probe.stderr!r}"
        )

    return {
        "bundle": str(bundle),
        "manifest": str(manifest_path),
        "manifest_sha256": hashlib.sha256(manifest_path.read_bytes()).hexdigest(),
        "current_release_version": current_release_version,
        "cli_version": expected_version,
        "daemon_rpc_version": daemon_version,
    }


def _build_bundle(repo: Path, target: Path, output: Path) -> list[str]:
    command = [
        "bash", str(repo / "scripts" / "rust" / "mkbundle.sh"),
        "--dev", "--stage", "2", "--out", str(output),
    ]
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(target)
    env["CARGO_INCREMENTAL"] = "0"
    env["CARGO_BUILD_JOBS"] = "6"
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    _run(command, cwd=repo, env=env)
    return command


def prepare_pair(out_root: Path) -> dict[str, Any]:
    """從 HEAD 暫時 worktree 建舊版，從原 worktree 建目前版。"""
    target = cargo_target_dir()
    out_root = out_root.resolve()
    if not _inside(out_root, target) or out_root == target:
        raise ValueError(f"artifact 輸出目錄必須是 CARGO_TARGET_DIR 的子目錄：{out_root}")
    if out_root.exists() and any(out_root.iterdir()):
        raise ValueError(f"artifact 輸出目錄必須不存在或為空：{out_root}")
    out_root.mkdir(parents=True, exist_ok=True)

    version_path = ROOT / "VERSION"
    original_version = version_path.read_bytes()
    current_version = original_version.decode("utf-8").strip()
    if current_version == OLD_VERSION:
        raise ValueError(f"目前版 VERSION 不可等於舊版 {OLD_VERSION}")
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    head = _run(["git", "rev-parse", "HEAD"], cwd=ROOT, env=env).strip()
    source_status = _run(
        ["git", "status", "--porcelain", "--untracked-files=all"], cwd=ROOT, env=env
    ).splitlines()
    if source_status:
        raise RuntimeError(f"雙版本 bundle 必須由乾淨來源建置：{source_status}")
    source_sha256 = _source_fingerprints()
    old_source = out_root / "old-source"
    old_bundle = out_root / "bundle-old"
    new_bundle = out_root / "bundle-new"
    add_command = ["git", "worktree", "add", "--detach", str(old_source), head]
    _run(add_command, cwd=ROOT, env=env)
    old_version_path = old_source / "VERSION"
    old_original_version = old_version_path.read_bytes()
    remove_command = ["git", "worktree", "remove", str(old_source)]
    old_build_command = [
        "bash", str(old_source / "scripts" / "rust" / "mkbundle.sh"),
        "--dev", "--stage", "2", "--out", str(old_bundle),
    ]

    try:
        old_version_path.write_text(f"{OLD_VERSION}\n", encoding="utf-8")
        try:
            old_env = dict(env)
            old_env["CARGO_TARGET_DIR"] = str(target)
            old_env["CARGO_INCREMENTAL"] = "0"
            old_env["CARGO_BUILD_JOBS"] = "6"
            _run(old_build_command, cwd=old_source, env=old_env)
        finally:
            old_version_path.write_bytes(old_original_version)

        old_status = _run(
            ["git", "status", "--porcelain", "--untracked-files=all"], cwd=old_source, env=env
        )
        if old_status:
            raise RuntimeError(f"暫時 worktree 還原 VERSION 後仍非乾淨：{old_status}")
        _run(remove_command, cwd=ROOT, env=env)

        if version_path.read_bytes() != original_version:
            raise RuntimeError("原 worktree 的 VERSION 在準備舊版後發生變動")
        new_build_command = _build_bundle(ROOT, target, new_bundle)
        if version_path.read_bytes() != original_version:
            raise RuntimeError("原 worktree 的 VERSION 在新版建置期間發生變動")

        old_info = verify_bundle(old_bundle, OLD_VERSION, target_dir=target)
        new_info = verify_bundle(new_bundle, current_version, target_dir=target)
        report = {
            "head": head,
            "source_status": source_status,
            "source_sha256": source_sha256,
            "environment": {
                "CARGO_TARGET_DIR": str(target),
                "CARGO_INCREMENTAL": "0",
                "CARGO_BUILD_JOBS": "6",
                "TMPDIR": os.environ.get("TMPDIR"),
                "PYTHONDONTWRITEBYTECODE": "1",
                "daemon_probe": "SERIALWRAP_* cleared; HOME and XDG roots temporary",
            },
            "old_version": OLD_VERSION,
            "new_version": current_version,
            "old_build_command": old_build_command,
            "new_build_command": new_build_command,
            "worktree_add_command": add_command,
            "worktree_remove_command": remove_command,
            "old": old_info,
            "new": new_info,
        }
        report_path = out_root / "bundle-pair.json"
        report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        return report
    finally:
        if old_source.exists():
            old_version_path.write_bytes(old_original_version)
            status = _run(
                ["git", "status", "--porcelain", "--untracked-files=all"], cwd=old_source, env=env
            )
            if status:
                raise RuntimeError(f"不刪除非乾淨暫時 worktree：{status}")
            _run(remove_command, cwd=ROOT, env=env)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-root", required=True, type=Path, help="位於 CARGO_TARGET_DIR 內的全新輸出目錄")
    args = parser.parse_args(argv)
    try:
        report = prepare_pair(args.out_root)
    except Exception as exc:  # noqa: BLE001 — 準備失敗必須明確非零退出
        print(f"prepare_v051_ci_thin_bundles: {type(exc).__name__}: {exc}", file=sys.stderr)
        return 1
    print(json.dumps(report, ensure_ascii=False, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
