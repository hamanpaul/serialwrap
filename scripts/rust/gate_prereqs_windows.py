#!/usr/bin/env python3
"""Windows 覆蓋率與測試 gate 共用前置（對應 Linux 的 scripts/rust/gate_prereqs.sh --ci）。

負責準備：
1. 獨立 target 建置的正式（no-fakes）CLI：`SW_TEST_SERIALWRAP_NO_FAKES`
2. 帶 `test-fakes` 的 Windows Stage 2 dev bundles（候選版 `bundle` 與舊版 `0.0.1` `base-bundle`，對齊 Linux `mkbundle.sh --dev --stage 2`）：
   `SW_TEST_SERIALWRAP`、`SW_TEST_FEATURE_BUNDLE`、`SW_TEST_BASE_BUNDLE`
3. 含 `pyyaml` 與 `jsonschema` 的測試 Python 路徑：`SW_TEST_PYTHON`

設計要點：
- 不動工作樹內任何受版控檔案（不寫 `embedded_code_fingerprint.bin`），確保 `git status` 維持乾淨。
- 建置一律清除外層 `RUSTFLAGS`／`CARGO_ENCODED_RUSTFLAGS`，避免污染獨立 target 或把插樁旗標帶進 no-fakes CLI。
- bundle 採與 Linux `gate_prereqs.sh` 相同的 Stage 2 形狀（`stage: "rust-2-dev"`、含 `components.daemon.state_schema`、
  `py/python.exe` 與 `py/sw_core`），manifest 產生直接重用 `scripts/rust/mkbundle_windows.py` 的 `build_stage_manifest`，
  並以 `contracts/release_manifest.schema.json` 驗證後才寫出。
- 注意：此測試前置 dev bundle 的 `py/python.exe` 僅複製宿主直譯器執行檔本體（不含完整 DLL 與標準函式庫），
  僅供 manifest 與 `SHA256SUMS` 雜湊核對，不可作為獨立嵌入式 Python 執行；需要執行 Python 的測試改讀 `SW_TEST_PYTHON`。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
OWNER_MARKER = ".mkbundle-owner"
BASE_VERSION = "0.0.1"


def _load_mkbundle_windows():
    """載入相鄰的 mkbundle_windows.py，共用語意與雜湊公式，不複製實作。"""
    import importlib.util

    module_path = pathlib.Path(__file__).with_name("mkbundle_windows.py")
    spec = importlib.util.spec_from_file_location("_serialwrap_mkbundle_windows", module_path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"無法載入相鄰模組：{module_path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _sha256_file(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _git_output(repo: pathlib.Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()


def _rustc_host_triple() -> str:
    out = subprocess.run(["rustc", "-vV"], capture_output=True, text=True, check=True).stdout
    matched = re.search(r"^host:\s*(\S+)", out, re.M)
    if matched is None:
        raise RuntimeError(f"無法從 rustc -vV 解析 host triple：{out!r}")
    return matched.group(1)


def _prepare_owned_dir(path: pathlib.Path) -> None:
    if path.exists():
        if not path.is_dir():
            raise RuntimeError(f"輸出路徑已存在且不是目錄：{path}")
        entries = list(path.iterdir())
        if entries and not (path / OWNER_MARKER).is_file():
            raise RuntimeError(f"拒絕覆寫非空且非 gate_prereqs_windows 建立的目錄：{path}")
        for entry in entries:
            if entry.is_dir() and not entry.is_symlink():
                shutil.rmtree(entry)
            else:
                entry.unlink()
    path.mkdir(parents=True, exist_ok=True)
    (path / OWNER_MARKER).write_text("gate_prereqs_windows.py 建立的測試前置目錄\n", encoding="utf-8")


def _stage_stage2_py_tree(repo: pathlib.Path, version_dir: pathlib.Path, python_exe: pathlib.Path) -> pathlib.Path:
    """佈署 Stage 2 dev bundle 的 `py/python.exe`、`py/sw_core` 與第三方授權檔，回傳 `py/sw_core`。

    `py/python.exe` 僅複製直譯器本體供雜湊核對（不含完整 DLL／stdlib，不可直接執行）。
    """
    py_dir = version_dir / "py"
    py_dir.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(python_exe, py_dir / "python.exe")
    package_dir = py_dir / "sw_core"
    shutil.copytree(
        repo / "sw_core",
        package_dir,
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc"),
    )
    shutil.copyfile(
        repo / "packaging" / "third-party" / "THIRD-PARTY-LICENSES-windows.txt",
        version_dir / "THIRD-PARTY-LICENSES.txt",
    )
    return package_dir


def _validate_manifest_schema(repo: pathlib.Path, manifest: dict) -> None:
    import jsonschema

    schema_path = repo / "contracts" / "release_manifest.schema.json"
    schema = json.loads(schema_path.read_text(encoding="utf-8"))
    validator = jsonschema.Draft202012Validator(schema)
    errors = sorted(validator.iter_errors(manifest), key=lambda err: list(err.path))
    if errors:
        summary = "; ".join(f"{'.'.join(map(str, e.path)) or '<root>'}: {e.message}" for e in errors[:5])
        raise RuntimeError(f"dev bundle release-manifest.json 未通過 schema 驗證：{summary}")


def assemble_stage2_dev_bundle(
    *,
    repo: pathlib.Path,
    out_dir: pathlib.Path,
    version: str,
    cli_exe: pathlib.Path,
    daemon_exe: pathlib.Path,
    target_triple: str,
    git_revision: str,
    contract_revision: str,
    python_exe: pathlib.Path | None = None,
    python_version: str | None = None,
) -> pathlib.Path:
    """組裝與 Linux `gate_prereqs.sh` 同階段的 Stage 2 Windows dev bundle（`stage: "rust-2-dev"`），回傳 `versions/<version>`。"""
    repo = repo.resolve()
    out_dir = out_dir.resolve()
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise ValueError(f"bundle version 格式不合法：{version!r}")
    if not cli_exe.is_file() or not daemon_exe.is_file():
        raise FileNotFoundError(f"缺少 CLI 或 daemon 執行檔：{cli_exe} / {daemon_exe}")
    runtime_src = (python_exe or pathlib.Path(sys.executable)).resolve()
    if not runtime_src.is_file():
        raise FileNotFoundError(f"缺少 Python runtime 執行檔：{runtime_src}")
    py_ver = python_version or ".".join(str(part) for part in sys.version_info[:3])

    sys.path.insert(0, str(repo))
    import sw_core.release_manifest as rm

    mkwin = _load_mkbundle_windows()
    _prepare_owned_dir(out_dir)

    version_dir = out_dir / "versions" / version
    vbin = version_dir / "bin"
    root_bin = out_dir / "bin"
    vbin.mkdir(parents=True, exist_ok=True)
    root_bin.mkdir(parents=True, exist_ok=True)

    staged_cli = vbin / "serialwrap.exe"
    staged_daemon = vbin / "serialwrapd.exe"
    shutil.copyfile(cli_exe, staged_cli)
    shutil.copyfile(daemon_exe, staged_daemon)
    shutil.copyfile(staged_cli, root_bin / "serialwrap.exe")
    shutil.copyfile(staged_daemon, root_bin / "serialwrapd.exe")
    package_dir = _stage_stage2_py_tree(repo, version_dir, runtime_src)
    py_dir = version_dir / "py"

    cli_sha = _sha256_file(staged_cli)
    daemon_sha = _sha256_file(staged_daemon)
    runtime_sha = _sha256_file(py_dir / "python.exe")
    # 與 Rust install_layout::tree_sha256_with_prefix(dir/py/sw_core, "sw_core/") 及 sw_core.release_manifest.package_tree_sha256 逐位元組對齊
    pkg_rels = rm._walk_files(str(package_dir), str(py_dir))
    package_tree = rm._digest_pairs((rel, str(py_dir.joinpath(*rel.split("/")))) for rel in pkg_rels)
    profiles_sha = rm.tree_sha256(str(package_dir / "assets" / "profiles"))
    manifest = mkwin.build_stage_manifest(
        version=version,
        stage="2",
        created_at=mkwin._created_at(repo, git_revision),
        target=target_triple,
        git_revision=git_revision,
        contract_revision=contract_revision,
        cli_sha=cli_sha,
        daemon_launcher_sha=daemon_sha,
        fingerprint=mkwin.rust_daemon_fingerprint(staged_daemon),
        runtime_sha=runtime_sha,
        py_version=py_ver,
        package_tree=package_tree,
        skill_sha=_sha256_file(package_dir / "assets" / "skill" / "SKILL.md"),
        skill_windows_sha=_sha256_file(package_dir / "assets" / "skill" / "SKILL_WINDOWS.md"),
        profiles_tree=profiles_sha,
        supervisor_sha=_sha256_file(package_dir / "systemd_units.py"),
        task_xml_template_sha=mkwin._task_xml_template_sha(
            repo / "crates" / "sw-pal" / "src" / "service_ctl.rs"
        ),
        dev=True,
    )
    _validate_manifest_schema(repo, manifest)

    manifest_path = version_dir / "release-manifest.json"
    with manifest_path.open("w", encoding="utf-8", newline="\n") as handle:
        json.dump(manifest, handle, ensure_ascii=False, indent=2, sort_keys=True)
        handle.write("\n")

    rows: list[tuple[str, str]] = []
    for directory, _dirs, files in os.walk(version_dir, followlinks=False):
        for name in files:
            path = pathlib.Path(directory) / name
            relative = path.relative_to(version_dir).as_posix()
            if relative in {"release-manifest.json", "SHA256SUMS"}:
                continue
            rows.append((relative, _sha256_file(path)))
    rows.sort(key=lambda item: item[0].encode("utf-8"))
    with (version_dir / "SHA256SUMS").open("w", encoding="utf-8", newline="\n") as handle:
        for relative, digest in rows:
            handle.write(f"{digest}  {relative}\n")

    current = {
        "backup_dir": None,
        "bundle_version": version,
        "dir": f"versions/{version}",
        "previous": None,
        "switched_at": "gate-prereqs-windows",
    }
    with (root_bin / "current-release.json").open("w", encoding="utf-8", newline="\n") as handle:
        json.dump(current, handle, ensure_ascii=False, indent=2, sort_keys=True)
        handle.write("\n")

    return version_dir


def _clean_cargo_env(target_dir: pathlib.Path) -> dict[str, str]:
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(target_dir)
    env.pop("RUSTFLAGS", None)
    env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    return env


def _run_cargo(repo: pathlib.Path, target_dir: pathlib.Path, args: list[str]) -> None:
    cmd = ["cargo", *args]
    print("gate_prereqs_windows:", " ".join(cmd), flush=True)
    subprocess.run(cmd, cwd=repo, env=_clean_cargo_env(target_dir), check=True)


def build_prereqs(repo: pathlib.Path, prereqs_root: pathlib.Path | None = None) -> dict[str, str]:
    repo = repo.resolve()
    version = (repo / "VERSION").read_text(encoding="utf-8").strip()
    git_revision = _git_output(repo, "rev-parse", "HEAD")
    contract_revision = _git_output(repo, "rev-parse", "HEAD:contracts")
    host_triple = _rustc_host_triple()
    prereqs = (prereqs_root or (repo / "target" / "s2-par" / "gpz" / "prereqs")).resolve()
    no_fakes_target = prereqs / "no-fakes-target"
    dev_target = prereqs / "dev-target"
    feature_bundle = prereqs / "bundle"
    base_bundle = prereqs / "base-bundle"
    exe = ".exe" if "windows" in host_triple else ""

    _run_cargo(repo, no_fakes_target, ["build", "-p", "sw-cli", "--no-default-features", "--bin", "serialwrap"])
    _run_cargo(repo, dev_target, ["build", "-p", "sw-daemon", "--features", "test-fakes", "--bin", "serialwrapd"])
    _run_cargo(repo, dev_target, ["build", "-p", "sw-cli", "--features", "test-fakes", "--bin", "serialwrap"])

    no_fakes_cli = no_fakes_target / "debug" / f"serialwrap{exe}"
    dev_cli = dev_target / "debug" / f"serialwrap{exe}"
    dev_daemon = dev_target / "debug" / f"serialwrapd{exe}"
    for p in (no_fakes_cli, dev_cli, dev_daemon):
        if not p.is_file():
            raise RuntimeError(f"建置後找不到預期執行檔：{p}")

    assemble_stage2_dev_bundle(
        repo=repo,
        out_dir=base_bundle,
        version=BASE_VERSION,
        cli_exe=dev_cli,
        daemon_exe=dev_daemon,
        target_triple=host_triple,
        git_revision=git_revision,
        contract_revision=contract_revision,
    )
    assemble_stage2_dev_bundle(
        repo=repo,
        out_dir=feature_bundle,
        version=version,
        cli_exe=dev_cli,
        daemon_exe=dev_daemon,
        target_triple=host_triple,
        git_revision=git_revision,
        contract_revision=contract_revision,
    )

    return {
        "SW_TEST_SERIALWRAP_NO_FAKES": str(no_fakes_cli),
        "SW_TEST_SERIALWRAP": str(feature_bundle / "bin" / "serialwrap.exe"),
        "SW_TEST_FEATURE_BUNDLE": str(feature_bundle),
        "SW_TEST_BASE_BUNDLE": str(base_bundle),
        "SW_TEST_PYTHON": str(pathlib.Path(sys.executable).resolve()),
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--ci", action="store_true", help="CI 模式：跳過本機主機預檢，建置 Windows 測試前置")
    ap.add_argument("--root", default=str(REPO_ROOT), help="repo 根目錄")
    ap.add_argument("--out", help="前置輸出根目錄（預設 <root>/target/s2-par/gpz/prereqs）")
    ap.add_argument("--github-env", action="store_true", help="將環境變數追加寫入 GITHUB_ENV")
    args = ap.parse_args(argv)

    # 先確認必要 Python 相依已安裝，提早失敗而不是在測試中期才爆
    import jsonschema  # noqa: F401
    import yaml  # noqa: F401

    exports = build_prereqs(
        pathlib.Path(args.root),
        pathlib.Path(args.out) if args.out else None,
    )
    for k, v in exports.items():
        print(f"{k}={v}")
    if args.github_env:
        gh_env = os.environ.get("GITHUB_ENV")
        if not gh_env:
            raise RuntimeError("指定 --github-env 但未設定 GITHUB_ENV 環境變數")
        with open(gh_env, "a", encoding="utf-8", newline="\n") as handle:
            for k, v in exports.items():
                handle.write(f"{k}={v}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
