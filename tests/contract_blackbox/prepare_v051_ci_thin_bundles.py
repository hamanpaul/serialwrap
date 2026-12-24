#!/usr/bin/env python3
"""準備並核對 ci-thin 更新黑箱使用的 0.4.1／目前版 bundle。"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import shlex
import subprocess
import sys
import tempfile
import tarfile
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
    # 與 prepare_pair 的輸出根一致：系統暫存目錄也可（G5 在長 worktree 下需要短路徑）。
    system_temp = Path(tempfile.gettempdir()).resolve()
    if not (_inside(bundle, repo) or _inside(bundle, target) or _inside(bundle, system_temp)):
        raise AssertionError(f"bundle 必須位於本 worktree、CARGO_TARGET_DIR 或系統暫存目錄：{bundle}")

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
    # Stage 3 ID-6：這裡啟動的是另一個 bundle 的 daemon，只為取版本，不是受測 daemon。只放進 probe 子行程的環境。
    probe_env["SW_STAGE3_DAEMON_ROLE"] = "auxiliary"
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


def _make_old_source_snapshot(
    repo: Path,
    out_root: Path,
    head: str,
    env: dict[str, str],
) -> tuple[Path, Path, str, str]:
    """從 HEAD 封存來源，為 mkbundle 提供唯讀 revision metadata，不建立 Git worktree。"""
    archive_path = out_root / "source-old.tar"
    source_root = out_root / "source-old"
    _run(
        ["git", "archive", "--format=tar", f"--output={archive_path}", head],
        cwd=repo,
        env=env,
    )
    source_root.mkdir()
    with tarfile.open(archive_path, "r:") as archive:
        archive.extractall(source_root, filter="data")
    archive_sha256 = _sha256_file(archive_path)
    archive_path.unlink()

    contract_revision = _run(
        ["git", "rev-parse", f"{head}:contracts"],
        cwd=repo,
        env=env,
    ).strip()
    if not contract_revision:
        raise RuntimeError("無法讀取來源 contract revision")
    # mkbundle 以 HEAD 的提交時間當 manifest 的 created_at（可重現建置，v053 E3 P7）。
    commit_epoch = _run(["git", "log", "-1", "--format=%ct", head], cwd=repo, env=env).strip()
    if not commit_epoch.isdigit():
        raise RuntimeError("無法讀取來源提交時間")
    version_path = source_root / "VERSION"
    # Windows 的文字模式會把 \n 寫成 \r\n；VERSION 由 sw-proto include_str! 內嵌，必須保持 LF。
    version_path.write_bytes(f"{OLD_VERSION}\n".encode("utf-8"))

    git_shim_dir = out_root / "git-bin"
    git_shim_dir.mkdir()
    git_shim = git_shim_dir / "git"
    source_literal = shlex.quote(str(source_root))
    head_literal = shlex.quote(head)
    contracts_literal = shlex.quote(contract_revision)
    git_shim.write_text(
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        "if [[ \"$#\" -eq 4 && \"$1\" == -C && \\\n"
        f"      \"$2\" == {source_literal} && \"$3\" == rev-parse ]]; then\n"
        "  case \"$4\" in\n"
        f"    HEAD) printf '%s\\n' {head_literal} ;;\n"
        f"    HEAD:contracts) printf '%s\\n' {contracts_literal} ;;\n"
        "    *) exit 64 ;;\n"
        "  esac\n"
        "  exit 0\n"
        "fi\n"
        f"if [[ \"$*\" == \"-C \"{source_literal}\" log -1 --format=%ct HEAD\" ]]; then\n"
        f"  printf '%s\\n' {commit_epoch}\n"
        "  exit 0\n"
        "fi\n"
        "printf 'bundle source git query is unsupported: %s\\n' \"$*\" >&2\n"
        "exit 64\n",
        encoding="utf-8",
    )
    git_shim.chmod(0o755)
    return source_root, git_shim_dir, contract_revision, archive_sha256


def prepare_pair(out_root: Path) -> dict[str, Any]:
    """從同一個乾淨 HEAD 建 0.4.1／目前版；舊版來源只存在於 artifact 快照。"""
    target = cargo_target_dir()
    out_root = out_root.resolve()
    # 允許的輸出根：CARGO_TARGET_DIR（核准的 artifact 根），或系統暫存目錄（G5 測試在長 worktree 下
    # 需要短路徑，避免 Windows 路徑長度上限；cargo 產物仍寫在 CARGO_TARGET_DIR）。
    system_temp = Path(tempfile.gettempdir()).resolve()
    allowed = [root for root in (target, system_temp) if _inside(out_root, root) and out_root != root]
    if not allowed:
        raise ValueError(f"artifact 輸出目錄必須是 CARGO_TARGET_DIR 或系統暫存目錄的子目錄：{out_root}")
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
    old_bundle = out_root / "bundle-old"
    new_bundle = out_root / "bundle-new"
    old_source, git_shim_dir, contract_revision, old_source_archive_sha256 = _make_old_source_snapshot(
        ROOT,
        out_root,
        head,
        env,
    )
    old_build_command = [
        "bash", str(old_source / "scripts" / "rust" / "mkbundle.sh"),
        "--dev", "--stage", "2", "--version-override", OLD_VERSION, "--out", str(old_bundle),
    ]

    old_env = dict(env)
    old_env["CARGO_TARGET_DIR"] = str(target)
    old_env["CARGO_INCREMENTAL"] = "0"
    old_env["CARGO_BUILD_JOBS"] = "6"
    old_env["PATH"] = f"{git_shim_dir}{os.pathsep}{old_env.get('PATH', '')}"
    # 舊快照與目前來源共用 CARGO_TARGET_DIR；sw-proto 在編譯時內嵌版本（mkbundle 設的 SW_BUNDLE_VERSION，
    # 沒有設時為 VERSION 檔），每次切換來源前清除該 crate，避免 Cargo 重用另一版來源的編譯結果。
    _run(["cargo", "clean", "-p", "sw-proto"], cwd=ROOT, env=old_env)
    # 舊版來源是 HEAD 的隔離快照，只有快照內 VERSION 改為 0.4.1；SIGTERM 或建置失敗
    # 都不會改寫目前 worktree，也不會與其他工作競爭 VERSION。
    _run(old_build_command, cwd=old_source, env=old_env)
    if version_path.read_bytes() != original_version:
        raise RuntimeError("準備舊版 bundle 期間目前 worktree 的 VERSION 發生變動")

    # 理由同上：建新版前清除 sw-proto，避免 Cargo 重用舊快照的 0.4.1 編譯結果。
    current_build_env = dict(env)
    current_build_env.update(
        {
            "CARGO_TARGET_DIR": str(target),
            "CARGO_INCREMENTAL": "0",
            "CARGO_BUILD_JOBS": "6",
        }
    )
    _run(["cargo", "clean", "-p", "sw-proto"], cwd=ROOT, env=current_build_env)
    new_build_command = _build_bundle(ROOT, target, new_bundle)
    if version_path.read_bytes() != original_version:
        raise RuntimeError("新版 bundle 建置期間 VERSION 發生變動")
    final_status = _run(
        ["git", "status", "--porcelain", "--untracked-files=all"], cwd=ROOT, env=env
    ).splitlines()
    if final_status:
        raise RuntimeError(f"雙版本 bundle 建置後來源 worktree 不乾淨：{final_status}")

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
        "old_build_source": {
            "base_head": head,
            "source_root": str(old_source),
            "source_archive_sha256": old_source_archive_sha256,
            "version": OLD_VERSION,
            "version_sha256": _sha256_file(old_source / "VERSION"),
            "checkout_version_sha256": hashlib.sha256(original_version).hexdigest(),
            "git_revision": head,
            "contract_revision": contract_revision,
        },
        "old": old_info,
        "new": new_info,
    }
    report_path = out_root / "bundle-pair.json"
    report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return report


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
