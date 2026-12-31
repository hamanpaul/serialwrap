"""release workflow 的 Linux Rust bundle job 結構與步驟行為測試（RELEASE-TODO-01）。

以 PyYAML 解析 .github/workflows/release.yml，驗證：
- 新 job `publish-linux-bundle` 於 tag push 觸發、`needs: publish`，既有 wheel／PyInstaller exe job 保留；
- tag↔VERSION（及 Cargo workspace 版號）檢查、cargo build、mkbundle 正式候選、打包、SHA256SUMS、smoke、上傳的步驟與順序；
- 取出步驟的 shell 腳本以 bash 實際執行（假 bundle）：版號不符、smoke 任一條件不成立都必須非零結束；
- bundle runtime 必須以 ubuntu-24.04 系統 `/usr/bin/python3.12` 建立（OD-50；不得用 actions/setup-python 的
  hosted toolcache），smoke 斷言 `py/pyvenv.cfg` 的 `home = /usr/bin`，並在乾淨 ubuntu:24.04 容器
  （`--network none`、只唯讀掛載解開的 bundle）內啟動 on-demand daemon 確認可用（S1-3185c6d-1）。
Windows bundle（OD-78）由 `publish-windows-bundle` job 在 hosted windows-latest 建置：`needs: publish-linux-bundle`，
以 `scripts/rust/mkbundle-windows.ps1` 組裝、`scripts/rust/smoke-windows-bundle.ps1` 解開後 smoke，再合併 SHA256SUMS 上傳；
並支援 workflow_dispatch 對既有 tag 補傳（其餘 job 僅 tag push 執行）。
"""

from __future__ import annotations

import ast
import hashlib
import json
import os
import re
import shlex
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path
from typing import Any, Callable

import pytest
import yaml

# 本檔混合 memory_only（YAML 結構）與 process_rpc（bash 執行步驟），依規則 2 模組層只放平台 marker
pytestmark = [pytest.mark.posix_only]

REPO_ROOT = Path(__file__).resolve().parents[1]
RELEASE_YML = REPO_ROOT / ".github" / "workflows" / "release.yml"
JOB = "publish-linux-bundle"
BUNDLE_NAME = "serialwrap-${VERSION}-linux-x86_64"
TARBALL = f"dist/{BUNDLE_NAME}.tar.gz"
# 正式 CLI 只允許與 Python 對齊的系統設定路徑；其餘測試鉤子一律拒絕。
CLI_PARITY_HOOKS = {"SERIALWRAP_TEST_SYSTEM_CONFIG_PATH"}
CLI_FORBIDDEN_PARITY_HOOKS = {
    "SERIALWRAP_TEST_DEVICE_ALLOWLIST",
    "SERIALWRAP_TEST_KILL_AFTER_SAVE",
    "SERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVE",
}


def _load() -> dict[str, Any]:
    assert RELEASE_YML.is_file(), f"工作流程檔案不存在: {RELEASE_YML}"
    with open(RELEASE_YML, encoding="utf-8") as handle:
        doc = yaml.safe_load(handle)
    assert isinstance(doc, dict), "release.yml 根節點必須是 mapping"
    return doc


def _job() -> dict[str, Any]:
    jobs = _load().get("jobs", {})
    assert JOB in jobs, f"release.yml 缺少 {JOB!r} job"
    return jobs[JOB]


def _steps() -> list[dict[str, Any]]:
    steps = _job().get("steps", [])
    assert steps, f"{JOB} 缺少 steps"
    return steps


def _step(step_id: str) -> dict[str, Any]:
    for step in _steps():
        if step.get("id") == step_id:
            return step
    pytest.fail(f"{JOB} 缺少 id={step_id!r} 的步驟")


def _step_index(step_id: str) -> int:
    return [step.get("id") for step in _steps()].index(step_id)


def _run_step(step_id: str, cwd: Path, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    """以 GitHub Actions 的預設 shell（bash -e -o pipefail）執行步驟的 run 腳本。"""
    script = _step(step_id)["run"]
    full_env = {"PATH": os.environ["PATH"], "LC_ALL": "C.UTF-8", **env}
    return subprocess.run(
        ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", script],
        cwd=cwd,
        env=full_env,
        capture_output=True,
        text=True,
        timeout=120,
    )


@pytest.mark.memory_only
def test_release_workflow_triggers_on_tag_push():
    doc = _load()
    on = doc.get("on") if "on" in doc else doc.get(True)
    assert isinstance(on, dict) and "push" in on, f"release.yml 必須由 push 觸發: {on}"
    assert on["push"].get("tags") == ["v*"], f"release.yml 必須只由 v* tag push 觸發: {on['push']}"
    assert "branches" not in on["push"], "release.yml 不得由分支 push 觸發"


@pytest.mark.memory_only
def test_existing_wheel_and_windows_exe_jobs_are_kept():
    jobs = _load()["jobs"]
    for name in ("project-policy", "publish", "publish-windows-exe"):
        assert name in jobs, f"既有 job {name!r} 不得移除"
    publish_runs = "\n".join(step.get("run", "") for step in jobs["publish"]["steps"])
    assert "python3 -m build --wheel" in publish_runs
    assert 'gh release upload "$TAG_NAME" dist/*.whl --clobber' in publish_runs
    exe_runs = "\n".join(step.get("run", "") for step in jobs["publish-windows-exe"]["steps"])
    assert "python -m PyInstaller --noconfirm serialwrap.spec" in exe_runs
    assert "dist/serialwrap.exe dist/serialwrapd.exe" in exe_runs
    workflow_text = RELEASE_YML.read_text(encoding="utf-8")
    assert "CLI 不得含任何測試鉤子" not in workflow_text
    assert "逐名核准的 parity 鉤子" in workflow_text


@pytest.mark.memory_only
def test_linux_bundle_job_needs_publish_and_pins_toolchain():
    job = _job()
    # OD-50：Linux 使用者皆為 Ubuntu 24.04 以上；bundle runtime 綁定該版系統 /usr/bin/python3.12，runner 須釘同版。
    assert job.get("runs-on") == "ubuntu-24.04", f"{JOB} 必須 runs-on: ubuntu-24.04（OD-50）: {job.get('runs-on')}"
    needs = job.get("needs")
    needs = [needs] if isinstance(needs, str) else needs
    assert set(needs) == {"publish", "classify-tag", "find-rc-assets"}, (
        f"{JOB} 必須等既有 release 建立流程、tag 分類與 RC 探測完成: {needs}"
    )
    uses = [step.get("uses", "") for step in _steps()]
    assert any(u.startswith("actions/checkout@") for u in uses)
    assert "dtolnay/rust-toolchain@1.96.1" in uses, "Rust toolchain 必須釘 1.96.1（與 rust.yml、rust-toolchain.toml 一致）"


@pytest.mark.memory_only
def test_linux_bundle_job_builds_runtime_from_system_python():
    """S1-3185c6d-1：hosted toolcache Python 建的 venv 搬到使用者主機會缺 libpython／標準函式庫，daemon 無法啟動。"""
    uses = [step.get("uses", "") for step in _steps()]
    assert not any(u.startswith("actions/setup-python@") for u in uses), (
        f"{JOB} 不得用 actions/setup-python（hosted toolcache Python 不可搬移，S1-3185c6d-1）"
    )
    text = "\n".join(str(step.get("run", "")) for step in _steps())
    assert "hostedtoolcache" not in text, f"{JOB} 不得引用 hosted toolcache 的 Python"
    step = _step("system-python")
    assert _step_index("system-python") < _step_index("mkbundle"), "system-python 必須在 mkbundle 之前"
    run = step["run"]
    for needle in (
        "python3.12-venv",
        "/usr/bin/python3.12 -m venv",
        "contracts/cli_help/_meta.json",
        "pyyaml==6.0.3",
        "jsonschema==4.10.3",
        "GITHUB_PATH",
        "sys._base_executable",
    ):
        assert needle in run, f"system-python 步驟缺少 {needle!r}"
    for install in ("cargo-build", "mkbundle"):
        assert "pip install" not in _step(install)["run"]


@pytest.mark.memory_only
def test_linux_bundle_job_container_smoke_isolation():
    """容器 smoke：乾淨 ubuntu:24.04＋系統 python3.12、--network none、只唯讀掛載解開的 bundle，啟停 on-demand daemon。"""
    order = ["smoke", "container-smoke", "upload"]
    indexes = [_step_index(step_id) for step_id in order]
    assert indexes == sorted(indexes), f"{JOB} 步驟順序必須為 {order}: {indexes}"
    run = _step("container-smoke")["run"]
    assert "FROM ubuntu:24.04" in run
    assert "--no-install-recommends python3.12" in run
    for forbidden in ("python3-yaml", "python3-jsonschema", "python3-venv", "libpython3.12t64"):
        assert forbidden not in run, f"容器映像不得預裝 {forbidden}（bundle 必須自帶 runtime 依賴）"
    docker_run = [line for line in run.splitlines() if "docker run" in line]
    assert len(docker_run) == 1, f"container-smoke 只能有一個 docker run: {docker_run}"
    joined = _joined_command(run, "docker run")
    assert "--network none" in joined
    mounts = [tok for tok in joined.split() if tok in ("-v", "--volume", "--mount")]
    assert mounts == ["-v"], f"只能有一個 -v 掛載（解開的 bundle）: {joined}"
    assert '-v "$root:/opt/serialwrap:ro"' in joined, f"bundle 必須唯讀掛載: {joined}"
    for forbidden in ("GITHUB_WORKSPACE", "hostedtoolcache", "/dev/tty", "--device", "--privileged", "$PWD"):
        assert forbidden not in joined, f"docker run 不得帶入 {forbidden}: {joined}"
    for needle in (
        'root="$RUNNER_TEMP/smoke/serialwrap-${VERSION}-linux-x86_64"',
        "supervision_mode: on-demand",
        "SERIALWRAP_RUN_DIR",
        "SERIALWRAP_STATE_DIR",
        "SERIALWRAP_BY_ID_DIR",
        '"$B/bin/serialwrap" daemon start',
        '"$B/bin/serialwrap" daemon status',
        '"$B/bin/serialwrap" daemon stop',
        "-I -B -c 'import sw_core.daemon, yaml",
        "container smoke passed",
    ):
        assert needle in run, f"container-smoke 缺少 {needle!r}"


def _joined_command(script: str, start: str) -> str:
    """把以反斜線續行的 shell 命令接成一行，回傳以 `start` 開頭的那條命令。"""
    logical: list[str] = []
    buf = ""
    for line in script.splitlines():
        stripped = line.strip()
        if stripped.endswith("\\"):
            buf += stripped[:-1] + " "
            continue
        logical.append(buf + stripped)
        buf = ""
    matches = [line for line in logical if start in line]
    assert len(matches) == 1, f"找不到唯一的 {start!r} 命令: {matches}"
    return matches[0]


def _cargo_target_dir(env: dict[str, str]) -> Path:
    """依 cargo 執行環境解析 target 根目錄；相對路徑以 repo 根目錄為基準。"""
    configured = Path(env.get("CARGO_TARGET_DIR") or "target")
    return configured if configured.is_absolute() else REPO_ROOT / configured


@pytest.mark.memory_only
def test_cargo_target_dir_honors_relative_and_absolute_overrides():
    relative = "target/release-workflow-custom"
    absolute = REPO_ROOT / relative
    assert _cargo_target_dir({"CARGO_TARGET_DIR": relative}) == absolute
    assert _cargo_target_dir({"CARGO_TARGET_DIR": str(absolute)}) == absolute


@pytest.mark.memory_only
def test_linux_bundle_job_step_order():
    order = ["verify-version", "cargo-build", "mkbundle", "package", "smoke", "upload"]
    indexes = [_step_index(step_id) for step_id in order]
    assert indexes == sorted(indexes), f"{JOB} 步驟順序必須為 {order}: {indexes}"


@pytest.mark.memory_only
def test_linux_bundle_job_build_commands():
    assert "cargo build --release" in _step("cargo-build")["run"]
    mkbundle = _step("mkbundle")["run"]
    assert 'scripts/rust/mkbundle.sh --release-bundle --stage "$BUNDLE_STAGE" --profile release --out' in mkbundle
    assert "--version-override" not in mkbundle, "正式 bundle 不得以 --version-override 改版號（release 計畫 §2）"
    assert "--dev" not in mkbundle and "test-fakes" not in mkbundle
    assert BUNDLE_NAME in mkbundle


@pytest.mark.process_rpc
def test_release_profile_binary_excludes_test_hooks():
    """正式 CLI 僅保留 Python parity 系統設定路徑，其餘測試鉤子仍須排除。"""
    target_root = REPO_ROOT / "target"
    target_root.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="release-workflow-", dir=target_root) as target_dir:
        build_env = os.environ.copy()
        build_env["CARGO_TARGET_DIR"] = target_dir
        build = subprocess.run(
            [
                "cargo",
                "build",
                "--release",
                "--target",
                "x86_64-unknown-linux-gnu",
                "-p",
                "sw-cli",
            ],
            cwd=REPO_ROOT,
            env=build_env,
            capture_output=True,
            text=True,
            check=False,
        )
        assert build.returncode == 0, f"release profile 建置失敗：{build.stderr}"

        binary = _cargo_target_dir(build_env) / "x86_64-unknown-linux-gnu" / "release" / "serialwrap"
        assert binary.is_file(), f"release binary 不存在：{binary}"
        result = subprocess.run(
            ["strings", str(binary)],
            capture_output=True,
            text=True,
            check=False,
        )
        assert result.returncode == 0, f"strings 無法讀取 release binary：{result.stderr}"
        hook_names = set(re.findall(r"SERIALWRAP_TEST_[A-Za-z0-9_]*", result.stdout))
        assert hook_names == CLI_PARITY_HOOKS, (
            f"release CLI 只能含逐名核准的 parity hook {sorted(CLI_PARITY_HOOKS)}；實際為 {sorted(hook_names)}"
        )
        for marker in CLI_FORBIDDEN_PARITY_HOOKS:
            assert marker not in hook_names, f"release CLI 含 daemon 專用測試鉤子 {marker}"
        assert "SW_TEST_UPDATE_" not in result.stdout, "release CLI 含 SW_TEST_UPDATE_* 測試鉤子"


@pytest.mark.memory_only
def test_linux_bundle_job_packages_and_uploads_named_artifacts():
    package = _step("package")["run"]
    assert f"{BUNDLE_NAME}.tar.gz" in package
    assert "SHA256SUMS" in package and "sha256sum" in package
    upload = _step("upload")
    assert upload.get("env", {}).get("GH_TOKEN") == "${{ secrets.GITHUB_TOKEN }}"
    assert 'gh release upload "$TAG_NAME"' in upload["run"]
    assert f'"{TARBALL}"' in upload["run"] and "dist/SHA256SUMS" in upload["run"]
    assert "--clobber" in upload["run"]


@pytest.mark.memory_only
def test_v053_linux_bundle_job_packages_gzip_and_xz_with_release_assets():
    """P4／P7：tag 路徑以 release_assets.py 打包可重現的 tar.gz 與 tar.xz，兩者都進 SHA256SUMS 並上傳。"""
    package = _step("package")["run"]
    assert "python3 scripts/rust/release_assets.py package-linux-bundle" in package
    assert "tar -C" not in package and "-czf" not in package, "安裝包不得再以 tar -czf 另行打包"
    assert f'sha256sum "{BUNDLE_NAME}.tar.gz" "{BUNDLE_NAME}.tar.xz" > SHA256SUMS' in package
    upload = _step("upload")["run"]
    assert f'"dist/{BUNDLE_NAME}.tar.xz"' in upload


@pytest.mark.memory_only
def test_v053_windows_merge_keeps_and_verifies_linux_xz_row():
    """P4／G4：Windows 合併 SHA256SUMS 時保留 Linux xz 列；依版本檢查必要資產齊全並逐一核對雜湊。"""
    run = _win_step("upload")["run"]
    assert 'linux_xz="serialwrap-${VERSION}-linux-x86_64.tar.xz"' in run
    assert '--pattern "${linux_xz}"' in run
    assert "check-backfill-prereqs" in run and "verify-backfill-assets" in run
    assert "--ignore-missing" not in run
    assert '/  ${linux_xz}$/d' not in run, "不得刪除 Linux xz 列"


@pytest.mark.memory_only
def test_linux_bundle_job_smoke_covers_required_checks():
    smoke = _step("smoke")["run"]
    for needle in (
        "--version", "--help", "release-manifest.json", "sha256sum -c", "py/pyvenv.cfg",
        "home = /usr/bin", "scripts/rust/check_test_hook_markers.py",
    ):
        assert needle in smoke, f"smoke 步驟缺少 {needle!r}"


@pytest.mark.memory_only
def test_no_job_or_step_uses_continue_on_error():
    for name, job in _load()["jobs"].items():
        assert job.get("continue-on-error") not in (True, "true"), f"job {name} 不得 continue-on-error"
        for step in job.get("steps", []):
            assert step.get("continue-on-error") not in (True, "true"), f"job {name} 步驟不得 continue-on-error"


# ---- Windows bundle job（OD-78） ----

WIN_JOB = "publish-windows-bundle"
WIN_ZIP = "serialwrap-${VERSION}-windows-x86_64.zip"


def _win_job() -> dict[str, Any]:
    jobs = _load().get("jobs", {})
    assert WIN_JOB in jobs, f"release.yml 缺少 {WIN_JOB!r} job（OD-78）"
    return jobs[WIN_JOB]


def _win_steps() -> list[dict[str, Any]]:
    return _win_job()["steps"]


def _win_step(step_id: str) -> dict[str, Any]:
    for step in _win_steps():
        if step.get("id") == step_id:
            return step
    pytest.fail(f"{WIN_JOB} 缺少 id={step_id!r} 的步驟")


def _win_step_index(step_id: str) -> int:
    return [step.get("id") for step in _win_steps()].index(step_id)


@pytest.mark.memory_only
def test_windows_bundle_job_runs_on_hosted_windows_after_linux_bundle():
    job = _win_job()
    assert job.get("runs-on") == "windows-latest", "OD-78：以 GitHub hosted windows-latest 建置，不用自架 runner"
    needs = job.get("needs")
    needs = [needs] if isinstance(needs, str) else needs
    assert set(needs) == {"publish-linux-bundle", "classify-tag", "find-rc-assets"}, (
        f"正式 Windows bundle 必須等 Linux bundle 與正式版 fallback 判斷完成: {needs}"
    )
    assert job.get("timeout-minutes"), "必須設定 timeout-minutes"
    assert job["env"]["RUSTUP_TOOLCHAIN"] == "1.96.1-x86_64-pc-windows-gnu", "必須釘 gnu host toolchain（與 rust.yml 相同）"
    condition = str(job.get("if", ""))
    assert "workflow_dispatch" in condition and "publish-linux-bundle.result == 'success'" in condition
    assert "!cancelled()" in condition, "Linux job 被略過（workflow_dispatch）時仍須能執行"
    uses = [step.get("uses", "") for step in _win_steps()]
    assert sum(u.startswith("actions/checkout@") for u in uses) == 2, "需要建置腳本與（補傳時）tag 原始碼兩次 checkout"


@pytest.mark.memory_only
def test_workflow_dispatch_backfills_existing_tag_without_republishing_other_artifacts():
    doc = _load()
    on = doc.get("on") if "on" in doc else doc.get(True)
    dispatch = on.get("workflow_dispatch")
    assert isinstance(dispatch, dict), "OD-78：必須支援 workflow_dispatch 對既有 tag 補傳"
    tag_input = dispatch["inputs"]["tag"]
    assert tag_input["required"] is True and tag_input["type"] == "string"
    # publish-pytest-shard／publish-pytest／publish-pytest-re2-shard／publish-pytest-re2 是 publish 的測試 gate（拆分自 publish，擁有者 2026-12-13 裁決）：補傳同樣不得觸發。
    for name in (
        "project-policy", "publish", "publish-windows-exe", JOB,
        "publish-pytest-shard", "publish-pytest", "publish-pytest-re2-shard", "publish-pytest-re2",
    ):
        condition = str(doc["jobs"][name].get("if", ""))
        assert "github.event_name == 'push'" in condition, f"{name} 只能由 tag push 執行，補傳不得重發 wheel／exe／Linux bundle"
    env = _win_job()["env"]
    assert "workflow_dispatch" in env["TAG_NAME"] and "inputs.tag" in env["TAG_NAME"]
    assert "release-src" in env["SOURCE_DIR"]
    source_checkout = [s for s in _win_steps() if s.get("with", {}).get("path") == "release-src"]
    assert len(source_checkout) == 1
    assert source_checkout[0]["if"] == "${{ github.event_name == 'workflow_dispatch' }}"
    assert source_checkout[0]["with"]["ref"] == "refs/tags/${{ inputs.tag }}"


@pytest.mark.process_rpc
def test_windows_bundle_job_step_order_and_build_commands(tmp_path: Path):
    order = ["verify-version", "refuse-dispatch-overwrite", "download-com0com", "mkbundle", "smoke", "upload"]
    indexes = [_win_step_index(step_id) for step_id in order]
    assert indexes == sorted(indexes), f"{WIN_JOB} 步驟順序必須為 {order}: {indexes}"
    guard = _win_step("refuse-dispatch-overwrite")
    assert guard.get("if") == "${{ github.event_name == 'workflow_dispatch' }}"
    guard_script = guard["run"]
    assert "gh release view" in guard_script and "serialwrap-${VERSION}-windows-x86_64.zip" in guard_script
    steps = _win_steps()
    assert steps[0]["run"].strip() == "git config --global core.autocrlf false", "checkout 之前須關閉 autocrlf（位元組須與 Linux 一致）"
    mkbundle = _win_step("mkbundle")["run"]
    # 建包器與 imports 檢查的程式與參數由 backfill-argv 決定（G5）；這裡核對 workflow 執行它，並對實際 argv 做原有的核對。
    assert "backfill-run --kind build" in mkbundle and "backfill-run --kind imports" in mkbundle
    assert "windows-x86_64" in mkbundle
    src053 = _stage_053_source(tmp_path / "argv-src")
    repo_checkout = tmp_path / "argv-repo"
    out_dir = str(tmp_path / "argv-out" / "serialwrap-0.5.3-windows-x86_64")
    build_argv = _backfill_argv(
        "build", "v0.5.3", src053, repo_checkout, out=out_dir, com0com_zip="c0c.zip", zip_path="dist/z.zip",
        symbols_out=out_dir + "-debug", symbols_zip_path="dist/z-debug.zip",
    )
    imports_argv = _backfill_argv("imports", "v0.5.3", src053, repo_checkout, out=out_dir)
    assert build_argv[3].endswith("mkbundle-windows.ps1") and "-Stage" in build_argv and build_argv[build_argv.index("-Stage") + 1] == "2"
    assert "-ZipPath" in build_argv
    assert imports_argv[1].endswith("check_win_imports.py")
    # 分享端（issue 414）只在版本根，同樣要核對匯入的 DLL。
    assert [Path(item).name for item in imports_argv[2:]] == ["serialwrap.exe", "serialwrapd.exe", "serialwrap-share.exe"]
    for forbidden in ("-Prebuilt", "-AllowDirty", "test-fakes", "signtool", "Authenticode", "win-blackbox", "New-WindowsDevBundle"):
        assert forbidden not in mkbundle and forbidden not in " ".join(build_argv), f"正式 Windows bundle 不得使用 {forbidden}"
    provenance = _win_step("download-com0com")
    assert "PROVENANCE.json" in provenance["run"] and "upstream_url" in provenance["run"]
    # SourceForge 對 PowerShell 的 user agent 回傳 HTML 下載頁（HTTP 200），雜湊驗證必定失敗；只能用 curl.exe。
    download = provenance["run"]
    assert "Invoke-WebRequest" not in download and "Invoke-RestMethod" not in download
    curl_line = next(line for line in download.splitlines() if line.strip().startswith("curl.exe "))
    for flag in ("--fail", "--location", "--retry"):
        assert flag in curl_line, f"com0com 下載缺少 {flag}"
    after = download[download.index(curl_line) + len(curl_line):]
    assert "$LASTEXITCODE" in after.splitlines()[1], "curl.exe 失敗必須立即中止（原生程式不受 ErrorActionPreference 影響）"
    # 先確認是 zip，再交給 mkbundle 驗雜湊；網頁或截斷的檔案要在這一步就說清楚。
    assert "0x50" in after and "0x4B" in after
    assert after.index("0x50") < after.index("COM0COM_ZIP=")
    legacy_provenance = json.loads(
        (REPO_ROOT / "tests/fixtures/com0com/provenance-v0.5.0.json").read_text(encoding="utf-8")
    )
    assert "upstream_url" not in legacy_provenance
    assert legacy_provenance["upstream_file"] == "com0com-3.0.0.0-i386-and-x64-signed.zip"
    assert re.fullmatch(r"[0-9a-f]{32}", legacy_provenance["md5"])
    assert re.fullmatch(r"[0-9a-f]{64}", legacy_provenance["sha256"])
    assert "if (-not $upstreamUrl)" in provenance["run"]
    assert "https://sourceforge.net/projects/com0com/files/com0com/3.0.0.0/com0com-3.0.0.0-i386-and-x64-signed.zip/download" in provenance["run"]
    windows_script = (REPO_ROOT / "scripts/rust/mkbundle-windows.ps1").read_text(encoding="utf-8-sig")
    assert "extract_com0com.py" in windows_script and "--provenance" in windows_script
    assert "(Join-Path $SourceRoot 'packaging\\com0com\\PROVENANCE.json')" in windows_script
    assert "'--source-root', $env:SOURCE_DIR" in _win_step("mkbundle")["run"]
    assert build_argv[build_argv.index("-SourceRoot") + 1] == str(src053)
    source_provenance = json.loads(
        (REPO_ROOT / "packaging/com0com/PROVENANCE.json").read_text(encoding="utf-8")
    )
    assert source_provenance["upstream_url"].startswith(
        "https://sourceforge.net/projects/com0com/files/com0com/3.0.0.0/"
    )
    assert source_provenance["upstream_file"] == "com0com-3.0.0.0-i386-and-x64-signed.zip"
    assert "extract_com0com.py" in (REPO_ROOT / "scripts/rust/mkbundle-windows.ps1").read_text(encoding="utf-8-sig")
    assert "-Com0comZip" in build_argv and "-Com0comFixture" not in mkbundle and "-Com0comFixture" not in build_argv
    assert "-Com0comFixture" not in "\n".join(step.get("run", "") for step in steps)
    assert "VERSION=" in _win_step("verify-version")["run"]
    smoke = _win_step("smoke")["run"]
    smoke_argv = _backfill_argv("smoke", "v0.5.3", src053, repo_checkout, zip_path="dist/z.zip")
    assert "backfill-run --kind smoke" in smoke
    assert smoke_argv[3].endswith("smoke-windows-bundle.ps1") and "-Zip" in smoke_argv
    setup_python = [s for s in steps if str(s.get("uses", "")).startswith("actions/setup-python@")]
    assert len(setup_python) == 1 and setup_python[0]["with"]["python-version"] == "3.12.3"

    fakebin = tmp_path / "fakebin"
    fakebin.mkdir()
    fake_gh = fakebin / "gh"
    fake_gh.write_text(
        "#!/bin/sh\n"
        "[ \"$1 $2\" = 'release view' ] || exit 9\n"
        "[ \"${GH_FAIL:-0}\" = 0 ] || exit 8\n"
        "echo \"draft:${IS_DRAFT:-false}\"\n"
        "printf '%s\\n' \"${ASSET_NAMES:-}\"\n",
        encoding="utf-8",
    )
    fake_gh.chmod(0o755)

    def run_guard(asset_names: str = "", *, gh_fail: bool = False, draft: bool = False) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", guard_script],
            cwd=tmp_path,
            env={
                **os.environ,
                "PATH": f"{fakebin}:{os.environ['PATH']}",
                "TAG_NAME": "v0.5.0",
                "VERSION": "0.5.0",
                "ASSET_NAMES": asset_names,
                "GH_FAIL": "1" if gh_fail else "0",
                "IS_DRAFT": "true" if draft else "false",
            },
            capture_output=True,
            text=True,
            timeout=10,
        )

    existing = run_guard("serialwrap-0.5.0-windows-x86_64.zip")
    assert existing.returncode != 0
    assert "拒絕覆寫" in existing.stdout + existing.stderr
    assert "--clobber" not in guard_script
    assert run_guard("serialwrap-0.5.0-linux-x86_64.tar.gz").returncode == 0
    assert run_guard(gh_fail=True).returncode != 0, "無法確認既有資產時必須 fail-closed"
    assert run_guard("serialwrap-0.5.0-linux-x86_64.tar.gz", draft=True).returncode != 0, "正式流程未完成的草稿不得由補傳改寫"


@pytest.mark.memory_only
def test_windows_bundle_job_uploads_zip_with_merged_sha256sums():
    upload = _win_step("upload")
    assert upload.get("shell") == "bash"
    assert upload.get("env", {}).get("GH_TOKEN") == "${{ secrets.GITHUB_TOKEN }}"
    run = upload["run"]
    for needle in (
        "gh release download",
        "--pattern SHA256SUMS",
        "linux-x86_64.tar.gz",
        'sed -i "/  ${zip_name}$/d"',
        '"dist/${zip_name}" merge/SHA256SUMS --clobber',
        "check-backfill-prereqs",
        "verify-backfill-assets",
    ):
        assert needle in run, f"upload 步驟缺少 {needle!r}"
    assert "--ignore-missing" not in run, "G4 禁止以 --ignore-missing 略過缺檔"
    assert "windows-x86_64.zip" in run


@pytest.mark.memory_only
def test_windows_bundle_scripts_enforce_release_invariants():
    marker_tree = ast.parse((REPO_ROOT / "tests/test_mkbundle_windows_sums.py").read_text(encoding="utf-8"))
    module_pytestmark = next(
        node.value
        for node in marker_tree.body
        if isinstance(node, ast.Assign) and any(isinstance(target, ast.Name) and target.id == "pytestmark" for target in node.targets)
    )
    assert {item.attr for item in module_pytestmark.elts if isinstance(item, ast.Attribute)} == {"core_portable"}
    marker_functions = {node.name: node for node in marker_tree.body if isinstance(node, ast.FunctionDef)}
    pure_test_names = (
        "test_valid_lines_are_parsed",
        "test_duplicate_path_is_rejected",
        "test_malformed_line_is_rejected",
        "test_illegal_path_is_rejected",
    )
    for name in pure_test_names:
        assert any(
            isinstance(decorator, ast.Attribute) and decorator.attr == "memory_only"
            for decorator in marker_functions[name].decorator_list
        ), f"{name} 應明確標示 memory_only"
    digest_decorators = marker_functions["test_com0com_component_digest_matches_rust_golden"].decorator_list
    assert any(
        isinstance(decorator, ast.Attribute) and decorator.attr == "process_rpc"
        for decorator in digest_decorators
    ), "會啟動子行程的摘要測試必須標示 process_rpc"

    build = (REPO_ROOT / "scripts/rust/mkbundle-windows.ps1").read_text(encoding="utf-8-sig")
    helper = (REPO_ROOT / "scripts/rust/mkbundle_windows.py").read_text(encoding="utf-8")
    smoke = (REPO_ROOT / "scripts/rust/smoke-windows-bundle.ps1").read_text(encoding="utf-8-sig")
    requirements = (REPO_ROOT / "scripts/rust/win-bundle-requirements.txt").read_text(encoding="utf-8")
    for needle in (
        "win-python-3.12.3.sha256",
        "--require-hashes",
        "win-bundle-requirements.txt",
        "embedded_code_fingerprint.bin",
        "SWFP1:000000000000",  # 蓋章後還原占位
        "'sw_core'",
        "Lib\\site-packages",
        "core.autocrlf",
    ):
        assert needle in build, f"mkbundle-windows.ps1 缺少 {needle!r}"
    code = "\n".join(
        line for line in re.sub(r"<#.*?#>", "", build, flags=re.S).splitlines() if not line.lstrip().startswith("#")
    )
    for forbidden in ("win-blackbox", "New-WindowsDevBundle", "test-fakes", "--features"):
        assert forbidden not in code, f"mkbundle-windows.ps1 的程式碼不得使用 {forbidden}（註解除外）"
    for needle in (
        "Com0comZip",
        "Com0comFixture",
        "SevenZip",
        "extract_com0com.py",
        "--require-com0com",
        "sw-com0com-helper.exe",
    ):
        assert needle in code, f"mkbundle-windows.ps1 缺少 com0com release 支援 {needle!r}"
    assert '"py/python.exe"' in helper and "bin/serialwrapd.exe" in helper
    assert "x86_64-pc-windows-gnu" in helper
    for needle in ("--version", "--help", "validate", "isolation", "setup --on-demand", "daemon start", "daemon stop", "COM999", "doctor",
                   "components.daemon.implementation"):
        assert needle in smoke, f"smoke-windows-bundle.ps1 缺少 {needle!r}"
    assert "pyyaml==6.0.3" in requirements and "pyserial==" in requirements
    assert requirements.count("--hash=sha256:") == 2

    lock = json.loads((REPO_ROOT / "tests/acceptance/l1_required.lock.json").read_text(encoding="utf-8"))
    windows_only = "tests/test_stage0_fakes.py::test_windows_native_marker_only_runs_on_nt"
    for set_id in ("p7_gate:python3-m-pytest-q-tests", "s21_gate:pytest_full"):
        linux_nodeids = set(lock["sets"][set_id]["linux"]["nodeids"])
        assert windows_only not in linux_nodeids, f"{set_id}.linux 不得凍結 Windows 專屬 SKIP 節點"
        assert not any(
            nodeid.startswith("tests/acceptance/l15/")
            and any(marker in nodeid for marker in ("::test_case[", "::test_scenario_rust[", "::test_s23_scenario["))
            for nodeid in linux_nodeids
        ), (
            f"{set_id}.linux 不得把需額外 daemon／bridge 證據的 L1.5 節點列為 pytest 必要項"
        )

def _fake_gh(bin_dir: Path, release_dir: Path, log: Path) -> None:
    bin_dir.mkdir(parents=True, exist_ok=True)
    script = bin_dir / "gh"
    script.write_text(
        "#!/bin/bash\n"
        f'echo "$@" >> "{log}"\n'
        'sub="$1 $2"; shift 2; tag="$1"; shift\n'
        f'rel="{release_dir}"\n'
        'if [ "$sub" = "release view" ]; then\n'
        '  case "$*" in *".isDraft") echo "${IS_DRAFT:-true}"; exit 0 ;; esac\n'
        '  for f in "$rel"/*; do [ -f "$f" ] && basename "$f"; done | sort\n'
        '  exit 0\n'
        'fi\n'
        'patterns=(); dest=.\n'
        'files=()\n'
        'while [ $# -gt 0 ]; do case "$1" in\n'
        '  --pattern) patterns+=("$2"); shift 2;;\n'
        '  --dir) dest="$2"; shift 2;;\n'
        '  --clobber) shift;;\n'
        '  *) files+=("$1"); shift;; esac; done\n'
        'mkdir -p "$dest"\n'
        'if [ "$sub" = "release download" ]; then\n'
        '  for pat in "${patterns[@]}"; do for f in "$rel"/$pat; do [ -e "$f" ] && cp "$f" "$dest/"; done; done\n'
        'elif [ "$sub" = "release upload" ]; then\n'
        '  for f in "${files[@]}"; do cp "$f" "$rel/"; done\n'
        'else exit 9; fi\n',
        encoding="utf-8",
    )
    script.chmod(0o755)


def _run_upload_step(tmp_path: Path, *, linux_row: bool, stale_windows_row: bool, lost_sums: bool = False, public: bool = False) -> tuple[subprocess.CompletedProcess[str], Path, Path]:
    version = FAKE_VERSION
    tag = f"v{version}"
    release = tmp_path / "release"
    release.mkdir(parents=True)
    work = tmp_path / "work"
    (work / "dist").mkdir(parents=True)
    for name in ("release_assets.py", "release_symbols.py", "com0com_digest.py", "extract_com0com.py", "share_bootstrap.py"):
        dst = work / "scripts" / "rust" / name
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_bytes((REPO_ROOT / "scripts" / "rust" / name).read_bytes())
    linux_name = f"serialwrap-{version}-linux-x86_64.tar.gz"
    linux_xz = f"serialwrap-{version}-linux-x86_64.tar.xz"
    linux_debug = f"serialwrap-{version}-linux-x86_64-debug.tar.gz"
    zip_name = f"serialwrap-{version}-windows-x86_64.zip"
    symbols_name = f"serialwrap-{version}-windows-x86_64-debug.zip"
    linux_bytes = b"linux-bundle"
    linux_xz_bytes = b"linux-bundle-xz"
    linux_debug_bytes = b"linux-debug-symbols"
    (release / linux_name).write_bytes(linux_bytes)
    (release / linux_xz).write_bytes(linux_xz_bytes)
    (release / linux_debug).write_bytes(linux_debug_bytes)
    rows = []
    if linux_row:
        rows.append(f"{hashlib.sha256(linux_bytes).hexdigest()}  {linux_name}\n")
        rows.append(f"{hashlib.sha256(linux_xz_bytes).hexdigest()}  {linux_xz}\n")
        rows.append(f"{hashlib.sha256(linux_debug_bytes).hexdigest()}  {linux_debug}\n")
    rows.append(f"{'0' * 64}  serialwrap-{version}-py3-none-any.whl\n")
    if stale_windows_row:
        rows.append(f"{'f' * 64}  {zip_name}\n")
        rows.append(f"{'e' * 64}  {symbols_name}\n")
        rows.append(f"{'d' * 64}  serialwrap-share-{version}.ps1\n")
    (release / "SHA256SUMS").write_text("".join(rows), encoding="utf-8")
    zip_bytes = b"windows-bundle-bytes"
    (work / "dist" / zip_name).write_bytes(zip_bytes)
    # v053 S3：Windows job 同時上傳獨立的符號資產，並把它列進同一份 SHA256SUMS。
    (work / "dist" / symbols_name).write_bytes(b"windows-symbols-bytes")
    (work / "dist" / f"serialwrap-share-{version}.ps1").write_bytes(b"share-script-bytes")
    extra_env: dict[str, str] = {}
    if lost_sums:
        # tag 流程重跑：前次上傳中斷，Release 上已沒有 SHA256SUMS，只剩 Linux job 記下的摘要。
        (release / "SHA256SUMS").unlink()
        extra_env = {"LINUX_SUMS": "".join(rows[:3]).rstrip("\n"), "GITHUB_OUTPUT": str(tmp_path / "out"), "IS_DRAFT": str(not public).lower()}
    log = tmp_path / "gh.log"
    _fake_gh(tmp_path / "fakebin", release, log)
    script = _win_step("upload")["run"]
    res = subprocess.run(
        ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", script],
        cwd=work,
        env={
            "PATH": f"{tmp_path / 'fakebin'}:{os.environ['PATH']}",
            "VERSION": version,
            "TAG_NAME": tag,
            "GH_TOKEN": "x",
            **extra_env,
        },
        capture_output=True,
        text=True,
        timeout=60,
    )
    return res, release, log


@pytest.mark.process_rpc
@pytest.mark.parametrize("stale", [False, True], ids=["first-upload", "re-upload-replaces-stale-row"])
def test_windows_upload_step_merges_sha256sums_and_keeps_linux_row(tmp_path, stale):
    res, release, log = _run_upload_step(tmp_path, linux_row=True, stale_windows_row=stale)
    assert res.returncode == 0, res.stdout + res.stderr
    zip_name = f"serialwrap-{FAKE_VERSION}-windows-x86_64.zip"
    linux_name = f"serialwrap-{FAKE_VERSION}-linux-x86_64.tar.gz"
    sums = (release / "SHA256SUMS").read_text(encoding="utf-8")
    assert "\r" not in sums
    lines = sums.splitlines()
    assert sum(line.endswith(f"  {zip_name}") for line in lines) == 1, "舊的 Windows 列必須被取代而非重複"
    assert f"{hashlib.sha256(b'windows-bundle-bytes').hexdigest()}  {zip_name}" in lines
    assert f"{hashlib.sha256(b'linux-bundle').hexdigest()}  {linux_name}" in lines, "Linux 列必須保留"
    assert any(line.endswith("-py3-none-any.whl") for line in lines), "其他既有列不得遺失"
    assert (release / zip_name).read_bytes() == b"windows-bundle-bytes"
    symbols_name = f"serialwrap-{FAKE_VERSION}-windows-x86_64-debug.zip"
    assert sum(line.endswith(f"  {symbols_name}") for line in lines) == 1, "符號資產列必須恰有一列（舊列被取代）"
    assert f"{hashlib.sha256(b'windows-symbols-bytes').hexdigest()}  {symbols_name}" in lines
    assert (release / symbols_name).read_bytes() == b"windows-symbols-bytes"
    share_name = f"serialwrap-share-{FAKE_VERSION}.ps1"
    assert [line for line in lines if line.endswith(f"  {share_name}")] == [f"{hashlib.sha256(b'share-script-bytes').hexdigest()}  {share_name}"]
    assert (release / share_name).read_bytes() == b"share-script-bytes"
    assert "--clobber" in log.read_text(encoding="utf-8")


@pytest.mark.process_rpc
def test_windows_upload_step_rebuilds_lost_sums_from_linux_job_output(tmp_path):
    res, release, _log = _run_upload_step(tmp_path, linux_row=True, stale_windows_row=False, lost_sums=True)
    assert res.returncode == 0, res.stdout + res.stderr
    assert len((release / "SHA256SUMS").read_text(encoding="utf-8").splitlines()) == 6
    out = (tmp_path / "out").read_text(encoding="utf-8").splitlines()
    assert out[0] == "sums<<EOF" and out[-1] == "EOF" and len(out) == 5 and all("windows" in n or "share" in n for n in out[1:-1])
    # 公開後單獨重跑本 job：上傳前就停止。
    res, _release, log = _run_upload_step(tmp_path / "public", linux_row=True, stale_windows_row=False, lost_sums=True, public=True)
    assert res.returncode != 0 and "release upload" not in log.read_text(encoding="utf-8")


@pytest.mark.process_rpc
def test_windows_upload_step_refuses_when_linux_row_missing(tmp_path):
    res, release, log = _run_upload_step(tmp_path, linux_row=False, stale_windows_row=False)
    assert res.returncode != 0
    assert "::error::" in res.stdout + res.stderr
    assert not (release / f"serialwrap-{FAKE_VERSION}-windows-x86_64.zip").exists(), "缺 Linux 列時不得上傳"
    assert not (release / f"serialwrap-{FAKE_VERSION}-windows-x86_64-debug.zip").exists(), "缺 Linux 列時不得上傳符號資產"
    assert "release upload" not in log.read_text(encoding="utf-8")


# ---- 步驟腳本行為（bash 實際執行） ----


def _verify_tree(tmp_path: Path, version: str, cargo_version: str) -> Path:
    root = tmp_path / "repo"
    root.mkdir()
    (root / "VERSION").write_text(version + "\n", encoding="utf-8")
    (root / "Cargo.toml").write_text(
        f'[workspace]\nmembers = []\n\n[workspace.package]\nversion = "{cargo_version}"\n', encoding="utf-8"
    )
    return root


@pytest.mark.process_rpc
@pytest.mark.parametrize(
    ("tag", "version", "cargo_version", "ok"),
    [
        ("v1.2.3", "1.2.3", "1.2.3", True),
        ("v1.2.4", "1.2.3", "1.2.3", False),
        ("1.2.3", "1.2.3", "1.2.3", False),
        ("v1.2.3", "1.2.3", "1.2.2", False),
    ],
)
def test_verify_version_step_fails_on_mismatch(tmp_path, tag, version, cargo_version, ok):
    root = _verify_tree(tmp_path, version, cargo_version)
    github_env = tmp_path / "github_env"
    github_env.write_text("", encoding="utf-8")
    res = _run_step("verify-version", root, {"TAG_NAME": tag, "GITHUB_ENV": str(github_env)})
    if ok:
        assert res.returncode == 0, res.stdout + res.stderr
        assert f"VERSION={version}" in github_env.read_text(encoding="utf-8").splitlines()
    else:
        assert res.returncode != 0, f"tag={tag} VERSION={version} Cargo={cargo_version} 必須失敗"
        assert "::error::" in res.stdout + res.stderr
        assert "VERSION=" not in github_env.read_text(encoding="utf-8")


FAKE_VERSION = "9.8.7"
# 以 ubuntu-24.04 系統 /usr/bin/python3.12 建立（經 build venv）的 runtime：home 指向 /usr/bin（OD-50）。
PYVENV_CFG = (
    "home = /usr/bin\n"
    "include-system-site-packages = false\n"
    "version = 3.12.3\n"
    "executable = /usr/bin/python3.12\n"
)
# actions/setup-python 建出的 runtime（S1-3185c6d-1 的失敗情境）。
TOOLCACHE_PYVENV_CFG = (
    "home = /opt/hostedtoolcache/Python/3.12.3/x64/bin\n"
    "include-system-site-packages = false\n"
    "version = 3.12.3\n"
    "executable = /opt/hostedtoolcache/Python/3.12.3/x64/bin/python3.12\n"
)


def _fake_bundle(runner_temp: Path, version: str = FAKE_VERSION) -> Path:
    """仿 mkbundle 正式候選佈局：bin/ symlink → versions/<V>/bin/，versions/<V>/ 含 manifest 與 SHA256SUMS。"""
    out = runner_temp / "bundle" / f"serialwrap-{version}-linux-x86_64"
    vdir = out / "versions" / version
    (vdir / "bin").mkdir(parents=True)
    (vdir / "py").mkdir()
    (vdir / "py" / "serialwrapd.py").write_text("# daemon\n", encoding="utf-8")
    (vdir / "py" / "pyvenv.cfg").write_text(PYVENV_CFG, encoding="utf-8")
    cli = vdir / "bin" / "serialwrap"
    cli.write_text(
        "#!/bin/sh\n"
        f'case "$1" in --version) echo "serialwrap {version}";; --help) echo "usage: serialwrap";; *) exit 2;; esac\n',
        encoding="utf-8",
    )
    cli.chmod(0o755)
    daemon = vdir / "bin" / "serialwrapd"
    daemon.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    daemon.chmod(0o755)
    manifest = {
        "bundle_version": version,
        "stage": "1A",
        "components": {"cli": {"version": version}, "daemon": {"version": version}},
        "pairing": {"cli_version": version, "daemon_version": version},
    }
    (vdir / "release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    _write_inner_sums(vdir)
    (out / "bin").mkdir()
    (out / "bin" / "serialwrap").symlink_to(f"../versions/{version}/bin/serialwrap")
    (out / "bin" / "serialwrapd").symlink_to(f"../versions/{version}/bin/serialwrapd")
    (out / ".mkbundle-owner").write_text("owner\n", encoding="utf-8")
    return out


def _write_inner_sums(vdir: Path) -> None:
    rows = []
    for path in sorted(p for p in vdir.rglob("*") if p.is_file()):
        rel = path.relative_to(vdir).as_posix()
        if rel in {"release-manifest.json", "SHA256SUMS"}:
            continue
        rows.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {rel}\n")
    (vdir / "SHA256SUMS").write_text("".join(rows), encoding="utf-8")


def _edit_manifest(vdir: Path, change: Callable[[dict[str, Any]], None]) -> None:
    path = vdir / "release-manifest.json"
    doc = json.loads(path.read_text(encoding="utf-8"))
    change(doc)
    path.write_text(json.dumps(doc), encoding="utf-8")


def _wrong_cli_version(vdir: Path) -> None:
    cli = vdir / "bin" / "serialwrap"
    cli.write_text(cli.read_text(encoding="utf-8").replace(f"serialwrap {FAKE_VERSION}", "serialwrap 0.0.1"))
    _write_inner_sums(vdir)


def _broken_help(vdir: Path) -> None:
    cli = vdir / "bin" / "serialwrap"
    cli.write_text(cli.read_text(encoding="utf-8").replace('echo "usage: serialwrap"', "exit 3"))
    _write_inner_sums(vdir)


def _test_fake_marker(vdir: Path) -> None:
    cli = vdir / "bin" / "serialwrap"
    cli.write_text(cli.read_text(encoding="utf-8") + "# SW_TEST_UPDATE_PAUSE_AFTER\n")
    _write_inner_sums(vdir)


def _pyvenv_cfg(content: str | None) -> Callable[[Path], None]:
    def mutate(vdir: Path) -> None:
        cfg = vdir / "py" / "pyvenv.cfg"
        if content is None:
            cfg.unlink()
        else:
            cfg.write_text(content, encoding="utf-8")
        _write_inner_sums(vdir)

    return mutate


def _stale_inner_sums(vdir: Path) -> None:
    (vdir / "py" / "serialwrapd.py").write_text("# tampered\n", encoding="utf-8")


BUNDLE_MUTATIONS: dict[str, Callable[[Path], None]] = {
    "cli_version_mismatch": _wrong_cli_version,
    "help_fails": _broken_help,
    "manifest_missing": lambda vdir: (vdir / "release-manifest.json").unlink(),
    "manifest_bundle_version": lambda vdir: _edit_manifest(vdir, lambda d: d.update(bundle_version="0.0.1")),
    "manifest_cli_version": lambda vdir: _edit_manifest(vdir, lambda d: d["components"]["cli"].update(version="0.0.1")),
    "manifest_daemon_version": lambda vdir: _edit_manifest(
        vdir, lambda d: d["components"]["daemon"].update(version="0.0.1")
    ),
    "manifest_sentinel_stage": lambda vdir: _edit_manifest(vdir, lambda d: d.update(stage="rust-1b-dev")),
    "test_fake_marker": _test_fake_marker,
    "inner_sums_stale": _stale_inner_sums,
}

# runtime 可攜性（S1-3185c6d-1）：失敗訊息必須點名 pyvenv.cfg，避免因其他原因誤判為通過。
PYVENV_MUTATIONS: dict[str, Callable[[Path], None]] = {
    "pyvenv_missing": _pyvenv_cfg(None),
    "pyvenv_home_toolcache": _pyvenv_cfg(TOOLCACHE_PYVENV_CFG),
    "pyvenv_home_usr_local": _pyvenv_cfg(PYVENV_CFG.replace("home = /usr/bin", "home = /usr/local/bin")),
    "pyvenv_home_prefix_only": _pyvenv_cfg(PYVENV_CFG.replace("home = /usr/bin", "home = /usr/bin/extra")),
    "pyvenv_system_site_packages": _pyvenv_cfg(
        PYVENV_CFG.replace("include-system-site-packages = false", "include-system-site-packages = true")
    ),
}


def _package_and_smoke(tmp_path: Path, mutate: Callable[[Path], None] | None = None,
                       after_package: Callable[[Path], None] | None = None):
    work = tmp_path / "work"
    work.mkdir()
    # package 步驟以 release_assets.py 打包（v053 E3），smoke 步驟呼叫測試鉤子檢查器；兩者連同匯入的模組都放進工作目錄。
    for name in ("check_test_hook_markers.py", "release_assets.py", "release_symbols.py",
                 "com0com_digest.py", "extract_com0com.py", "share_bootstrap.py"):
        staged = work / "scripts/rust" / name
        staged.parent.mkdir(parents=True, exist_ok=True)
        staged.write_bytes((REPO_ROOT / "scripts/rust" / name).read_bytes())
    runner_temp = tmp_path / "runner_temp"
    out = _fake_bundle(runner_temp)
    if mutate is not None:
        mutate(out / "versions" / FAKE_VERSION)
    env = {"VERSION": FAKE_VERSION, "RUNNER_TEMP": str(runner_temp)}
    package = _run_step("package", work, env)
    assert package.returncode == 0, package.stdout + package.stderr
    if after_package is not None:
        after_package(work)
    return work, _run_step("smoke", work, env)


@pytest.mark.process_rpc
def test_package_and_smoke_pass_on_well_formed_bundle(tmp_path):
    work, smoke = _package_and_smoke(tmp_path)
    assert smoke.returncode == 0, smoke.stdout + smoke.stderr
    tarball = work / "dist" / f"serialwrap-{FAKE_VERSION}-linux-x86_64.tar.gz"
    xz_tarball = work / "dist" / f"serialwrap-{FAKE_VERSION}-linux-x86_64.tar.xz"
    sums = (work / "dist" / "SHA256SUMS").read_text(encoding="utf-8")
    assert sums == "".join(
        f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n" for path in (tarball, xz_tarball)
    )
    with tarfile.open(tarball) as gz_archive, tarfile.open(xz_tarball) as xz_archive:
        assert gz_archive.getnames() == xz_archive.getnames(), "tar.gz 與 tar.xz 必須逐檔相同"
    with tarfile.open(tarball) as archive:
        names = archive.getnames()
        prefix = f"serialwrap-{FAKE_VERSION}-linux-x86_64"
        assert all(name == prefix or name.startswith(prefix + "/") for name in names)
        assert not any(name.endswith(".mkbundle-owner") for name in names), "owner marker 不得進入發佈 tarball"
        link = archive.getmember(f"{prefix}/bin/serialwrap")
        assert link.issym() and link.linkname == f"../versions/{FAKE_VERSION}/bin/serialwrap"


def _cli_version_output(output: str) -> Callable[[Path], None]:
    """只替換假 CLI 的版本輸出，並更新內層雜湊以隔離版本判定。"""
    def mutate(vdir: Path) -> None:
        cli = vdir / "bin" / "serialwrap"
        cli.write_text(
            "#!/bin/sh\n"
            f"case \"$1\" in --version) printf '%s\\n' {shlex.quote(output)};; "
            '--help) echo "usage: serialwrap";; *) exit 2;; esac\n',
            encoding="utf-8",
        )
        _write_inner_sums(vdir)

    return mutate


@pytest.mark.process_rpc
@pytest.mark.parametrize("suffix", ["", " (code 012345abcdef)"], ids=["plain", "fingerprint"])
def test_smoke_accepts_baseline_version_line(tmp_path, suffix):
    """A1：直接執行 workflow，兩種 Python 基線整行格式皆須成功。"""
    _, smoke = _package_and_smoke(tmp_path, mutate=_cli_version_output(f"serialwrap {FAKE_VERSION}{suffix}"))
    assert smoke.returncode == 0, smoke.stdout + smoke.stderr
    assert f"smoke passed for serialwrap-{FAKE_VERSION}" in smoke.stdout


@pytest.mark.process_rpc
@pytest.mark.parametrize(
    "output",
    [
        "",
        "serialwrap 9.8.70",
        "serialwrap 9x8x7",
        "serialwrap 0.0.1 (code 012345abcdef)",
        f"other {FAKE_VERSION}",
        f" serialwrap {FAKE_VERSION}",
        f"serialwrap {FAKE_VERSION} ",
        f"serialwrap {FAKE_VERSION}-dev",
        f"serialwrap {FAKE_VERSION} (code 012345abcde)",
        f"serialwrap {FAKE_VERSION} (code 012345abcdef0)",
        f"serialwrap {FAKE_VERSION} (code 012345ABCDEF)",
        f"serialwrap {FAKE_VERSION} (code 012345abcdeg)",
        f"serialwrap {FAKE_VERSION} (code 012345abcdef",
        f"serialwrap {FAKE_VERSION} (code 012345abcdef) extra",
        f"serialwrap {FAKE_VERSION} (code  012345abcdef)",
        f"serialwrap {FAKE_VERSION}\nextra",
        f"extra\nserialwrap {FAKE_VERSION} (code 012345abcdef)",
    ],
    ids=[
        "empty", "version-prefix", "version-regex-metacharacters", "wrong-version", "wrong-program",
        "leading-space", "trailing-space", "version-suffix", "short-fingerprint", "long-fingerprint",
        "uppercase-fingerprint", "non-hex-fingerprint", "missing-parenthesis", "extra-suffix",
        "extra-space", "extra-line-after", "extra-line-before",
    ],
)
def test_smoke_rejects_non_baseline_version_line(tmp_path, output):
    """A1：版本須整段相等；指紋與整行格式不符時必須在版本檢查失敗。"""
    _, smoke = _package_and_smoke(tmp_path, mutate=_cli_version_output(output))
    assert smoke.returncode != 0, smoke.stdout + smoke.stderr
    assert "bin/serialwrap --version" in smoke.stdout + smoke.stderr
    assert "smoke passed" not in smoke.stdout


@pytest.mark.process_rpc
@pytest.mark.parametrize("mutation", sorted(BUNDLE_MUTATIONS))
def test_smoke_fails_on_broken_bundle(tmp_path, mutation):
    _, smoke = _package_and_smoke(tmp_path, mutate=BUNDLE_MUTATIONS[mutation])
    assert smoke.returncode != 0, f"{mutation}: smoke 必須失敗\n{smoke.stdout}{smoke.stderr}"


@pytest.mark.process_rpc
def test_smoke_fails_when_tarball_does_not_match_sha256sums(tmp_path):
    def tamper(work: Path) -> None:
        with open(work / "dist" / f"serialwrap-{FAKE_VERSION}-linux-x86_64.tar.gz", "ab") as handle:
            handle.write(b"\0")

    _, smoke = _package_and_smoke(tmp_path, after_package=tamper)
    assert smoke.returncode != 0, smoke.stdout + smoke.stderr


@pytest.mark.process_rpc
@pytest.mark.parametrize("mutation", sorted(PYVENV_MUTATIONS))
def test_smoke_fails_on_non_portable_python_runtime(tmp_path, mutation):
    _, smoke = _package_and_smoke(tmp_path, mutate=PYVENV_MUTATIONS[mutation])
    assert smoke.returncode != 0, f"{mutation}: smoke 必須失敗\n{smoke.stdout}{smoke.stderr}"
    assert "pyvenv.cfg" in smoke.stdout + smoke.stderr, f"{mutation}: 失敗原因須為 pyvenv.cfg\n{smoke.stdout}{smoke.stderr}"


# ---- container-smoke（以假 docker 驗證步驟對 docker 結果的判定） ----


def _fake_docker(bin_dir: Path, run_script: str) -> Path:
    """假 docker：build 成功；run 時記錄參數、吃掉 stdin，再執行 `run_script`（模擬容器內結果）。"""
    bin_dir.mkdir(parents=True, exist_ok=True)
    log = bin_dir / "docker-args.log"
    docker = bin_dir / "docker"
    docker.write_text(
        "#!/bin/bash\n"
        f'printf "%s\\n" "$*" >> "{log}"\n'
        'case "$1" in\n'
        "  build) cat > /dev/null; echo sha256:fake; exit 0;;\n"
        f"  run) cat > /dev/null; {run_script};;\n"
        "  *) exit 0;;\n"
        "esac\n",
        encoding="utf-8",
    )
    docker.chmod(0o755)
    return log


def _container_smoke(tmp_path: Path, run_script: str) -> tuple[subprocess.CompletedProcess[str], Path]:
    work = tmp_path / "work"
    work.mkdir()
    runner_temp = tmp_path / "runner_temp"
    (runner_temp / "smoke" / f"serialwrap-{FAKE_VERSION}-linux-x86_64").mkdir(parents=True)
    log = _fake_docker(tmp_path / "fake-bin", run_script)
    env = {
        "VERSION": FAKE_VERSION,
        "RUNNER_TEMP": str(runner_temp),
        "PATH": f"{tmp_path / 'fake-bin'}{os.pathsep}{os.environ['PATH']}",
    }
    return _run_step("container-smoke", work, env), log


@pytest.mark.process_rpc
def test_container_smoke_passes_when_container_reports_success(tmp_path):
    res, log = _container_smoke(tmp_path, 'echo "container smoke passed for serialwrap-9.8.7"; exit 0')
    assert res.returncode == 0, res.stdout + res.stderr
    runs = [line for line in log.read_text(encoding="utf-8").splitlines() if line.startswith("run ")]
    assert len(runs) == 1, runs
    assert "--network none" in runs[0]
    assert f"{tmp_path}/runner_temp/smoke/serialwrap-{FAKE_VERSION}-linux-x86_64:/opt/serialwrap:ro" in runs[0]


@pytest.mark.process_rpc
@pytest.mark.parametrize(
    "run_script",
    [
        # 例：bundle runtime 在容器內載入失敗（S1-3185c6d-1）
        'echo "python3: error while loading shared libraries: libpython3.12.so.1.0" >&2; exit 127',
        # docker 成功結束卻沒有容器內的通過標記（腳本未實際執行）
        "exit 0",
    ],
    ids=["container_fails", "no_pass_marker"],
)
def test_container_smoke_fails_when_container_check_fails(tmp_path, run_script):
    res, _ = _container_smoke(tmp_path, run_script)
    assert res.returncode != 0, res.stdout + res.stderr
    assert "::error::" in res.stdout + res.stderr


# ---- G4：Windows 補傳上傳前確認 Linux 資產齊全、上傳後逐一核對存在與雜湊（不用 --ignore-missing）----


def _fake_gh_with_view(bin_dir: Path, release_dir: Path, log: Path) -> None:
    bin_dir.mkdir(parents=True, exist_ok=True)
    script = bin_dir / "gh"
    script.write_text(
        "#!/bin/bash\n"
        f'echo "$@" >> "{log}"\n'
        'sub="$1 $2"; shift 2; tag="$1"; shift\n'
        f'rel="{release_dir}"\n'
        'if [ "$sub" = "release view" ]; then\n'
        '  for f in "$rel"/*; do [ -f "$f" ] && basename "$f"; done | sort\n'
        '  exit 0\n'
        'fi\n'
        'patterns=(); dest=.; files=()\n'
        'while [ $# -gt 0 ]; do case "$1" in\n'
        '  --pattern) patterns+=("$2"); shift 2;;\n'
        '  --dir) dest="$2"; shift 2;;\n'
        '  --clobber) shift;;\n'
        '  *) files+=("$1"); shift;; esac; done\n'
        'mkdir -p "$dest"\n'
        'if [ "$sub" = "release download" ]; then\n'
        '  for pat in "${patterns[@]}"; do for f in "$rel"/$pat; do [ -e "$f" ] && cp "$f" "$dest/"; done; done\n'
        'elif [ "$sub" = "release upload" ]; then\n'
        '  for f in "${files[@]}"; do cp "$f" "$rel/"; done\n'
        'else exit 9; fi\n',
        encoding="utf-8",
    )
    script.chmod(0o755)


def _stage_upload_work(
    tmp_path: Path,
    *,
    version: str = "0.5.3",
    include_linux_gz: bool = True,
    include_linux_xz: bool = True,
    include_linux_debug: bool = True,
    list_linux_gz_row: bool = True,
    list_linux_xz_row: bool = True,
    list_linux_debug_row: bool = True,
    tamper_asset: str | None = None,
) -> tuple[subprocess.CompletedProcess[str], Path, Path]:
    release = tmp_path / "release"
    release.mkdir(parents=True)
    work = tmp_path / "work"
    (work / "dist").mkdir(parents=True)
    for name in ("release_assets.py", "release_symbols.py", "com0com_digest.py", "extract_com0com.py", "share_bootstrap.py"):
        dst = work / "scripts" / "rust" / name
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_bytes((REPO_ROOT / "scripts" / "rust" / name).read_bytes())

    gz_name = f"serialwrap-{version}-linux-x86_64.tar.gz"
    xz_name = f"serialwrap-{version}-linux-x86_64.tar.xz"
    dbg_name = f"serialwrap-{version}-linux-x86_64-debug.tar.gz"
    win_zip = f"serialwrap-{version}-windows-x86_64.zip"
    win_dbg = f"serialwrap-{version}-windows-x86_64-debug.zip"

    payloads = {
        gz_name: b"linux-gz-payload",
        xz_name: b"linux-xz-payload",
        dbg_name: b"linux-debug-payload",
    }
    if include_linux_gz:
        (release / gz_name).write_bytes(payloads[gz_name])
    if include_linux_xz:
        (release / xz_name).write_bytes(payloads[xz_name])
    if include_linux_debug:
        (release / dbg_name).write_bytes(payloads[dbg_name])

    rows = []
    if list_linux_gz_row:
        rows.append(f"{hashlib.sha256(payloads[gz_name]).hexdigest()}  {gz_name}\n")
    if list_linux_xz_row:
        rows.append(f"{hashlib.sha256(payloads[xz_name]).hexdigest()}  {xz_name}\n")
    if list_linux_debug_row:
        rows.append(f"{hashlib.sha256(payloads[dbg_name]).hexdigest()}  {dbg_name}\n")
    (release / "SHA256SUMS").write_text("".join(rows), encoding="utf-8")

    if tamper_asset is not None and (release / tamper_asset).exists():
        (release / tamper_asset).write_bytes(payloads[tamper_asset] + b"-tampered")

    (work / "dist" / win_zip).write_bytes(b"windows-zip-payload")
    (work / "dist" / win_dbg).write_bytes(b"windows-debug-payload")
    (work / "dist" / f"serialwrap-share-{version}.ps1").write_bytes(b"share-script-payload")

    log = tmp_path / "gh.log"
    _fake_gh_with_view(tmp_path / "fakebin", release, log)
    res = subprocess.run(
        ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", _win_step("upload")["run"]],
        cwd=work,
        env={
            "PATH": f"{tmp_path / 'fakebin'}:{os.environ['PATH']}",
            "VERSION": version,
            "TAG_NAME": f"v{version}",
            "GH_TOKEN": "x",
        },
        capture_output=True,
        text=True,
        timeout=60,
    )
    return res, release, log


@pytest.mark.process_rpc
def test_g4_windows_backfill_fails_before_upload_when_linux_gzip_missing(tmp_path: Path) -> None:
    """G4(a)：SHA256SUMS 仍留有 Linux gzip 列但實際資產已被刪除時，必須在上傳前就失敗，不得以 --ignore-missing 放行。"""
    res, release, log = _stage_upload_work(tmp_path, include_linux_gz=False, list_linux_gz_row=True)
    assert res.returncode != 0, f"缺 Linux gzip 必須失敗：\n{res.stdout}\n{res.stderr}"
    assert "release upload" not in log.read_text(encoding="utf-8"), "缺 Linux gzip 時不得先上傳 Windows 資產"
    assert not (release / "serialwrap-0.5.3-windows-x86_64.zip").exists()
    assert "--ignore-missing" not in _win_step("upload")["run"], "G4 禁止使用 sha256sum --ignore-missing"


@pytest.mark.process_rpc
@pytest.mark.parametrize("list_row", [True, False], ids=["listed-but-missing", "omitted-from-sums-and-missing"])
def test_g4_windows_backfill_fails_before_upload_when_linux_xz_missing(tmp_path: Path, list_row: bool) -> None:
    """G4(b)：0.5.3 缺少 Linux xz（無論 SHA256SUMS 有無列）時，必須在上傳前失敗，不得上傳 Windows 資產。"""
    res, release, log = _stage_upload_work(tmp_path, include_linux_xz=False, list_linux_xz_row=list_row)
    assert res.returncode != 0, f"缺 Linux xz 必須失敗：\n{res.stdout}\n{res.stderr}"
    assert "release upload" not in log.read_text(encoding="utf-8"), "缺 Linux xz 時不得先上傳 Windows 資產"
    assert not (release / "serialwrap-0.5.3-windows-x86_64.zip").exists()


@pytest.mark.process_rpc
@pytest.mark.parametrize(
    "tamper_asset",
    [
        "serialwrap-0.5.3-linux-x86_64.tar.gz",
        "serialwrap-0.5.3-linux-x86_64.tar.xz",
        "serialwrap-0.5.3-linux-x86_64-debug.tar.gz",
    ],
)
def test_g4_windows_backfill_fails_on_hash_mismatch(tmp_path: Path, tamper_asset: str) -> None:
    """G4(c)：任一必要資產（含 Linux debug）雜湊與 SHA256SUMS 不符時，上傳後核對必須失敗。"""
    res, _release, _log = _stage_upload_work(tmp_path, tamper_asset=tamper_asset)
    assert res.returncode != 0, f"{tamper_asset} 雜湊不符必須失敗：\n{res.stdout}\n{res.stderr}"


@pytest.mark.process_rpc
def test_g4_windows_backfill_succeeds_when_all_required_assets_present_and_verified(tmp_path: Path) -> None:
    """G4(d)：所有必要 Linux 與 Windows 資產齊全且雜湊相符時成功，且不使用 --ignore-missing。"""
    assert "--ignore-missing" not in _win_step("upload")["run"]
    res, release, _log = _stage_upload_work(tmp_path)
    assert res.returncode == 0, res.stdout + res.stderr
    sums = (release / "SHA256SUMS").read_text(encoding="utf-8")
    for name in (
        "serialwrap-0.5.3-linux-x86_64.tar.gz",
        "serialwrap-0.5.3-linux-x86_64.tar.xz",
        "serialwrap-0.5.3-linux-x86_64-debug.tar.gz",
        "serialwrap-0.5.3-windows-x86_64.zip",
        "serialwrap-0.5.3-windows-x86_64-debug.zip",
    ):
        assert f"  {name}\n" in sums and (release / name).is_file()


@pytest.mark.process_rpc
def test_g4_legacy_tag_with_listed_linux_xz_still_requires_the_xz_asset(tmp_path: Path) -> None:
    """G4（第 2 輪）：0.5.2 的 SHA256SUMS 已宣告 Linux xz 時，缺 xz 資產必須在上傳前失敗（不得被 0.5.2 的最小集合放行）。"""
    res, release, log = _stage_upload_work(
        tmp_path, version="0.5.2", include_linux_xz=False, list_linux_xz_row=True, list_linux_debug_row=False,
    )
    assert res.returncode != 0, f"舊版已列 xz 卻缺檔必須失敗：\n{res.stdout}\n{res.stderr}"
    assert "release upload" not in log.read_text(encoding="utf-8")
    assert not (release / "serialwrap-0.5.2-windows-x86_64.zip").exists()


@pytest.mark.process_rpc
def test_g4_legacy_tag_with_listed_linux_xz_verifies_its_hash_after_upload(tmp_path: Path) -> None:
    """G4（第 2 輪）：0.5.2 宣告了 Linux xz 且資產存在時，上傳後必須下載並核對雜湊，雜湊不符必須失敗。"""
    ok, _release, _log = _stage_upload_work(tmp_path / "ok", version="0.5.2", list_linux_debug_row=False)
    assert ok.returncode == 0, ok.stdout + ok.stderr
    bad, _release2, _log2 = _stage_upload_work(
        tmp_path / "bad", version="0.5.2", list_linux_debug_row=False,
        tamper_asset="serialwrap-0.5.2-linux-x86_64.tar.xz",
    )
    assert bad.returncode != 0, f"舊版 xz 雜湊不符必須失敗：\n{bad.stdout}\n{bad.stderr}"


@pytest.mark.process_rpc
def test_g4_legacy_tag_without_any_xz_row_still_succeeds(tmp_path: Path) -> None:
    """G4（第 2 輪）：0.5.2 沒有 xz 列也沒有 xz 資產（舊版的正常情況）維持成功。"""
    res, release, _log = _stage_upload_work(
        tmp_path, version="0.5.2", include_linux_xz=False, list_linux_xz_row=False, list_linux_debug_row=False,
    )
    assert res.returncode == 0, res.stdout + res.stderr
    assert (release / "serialwrap-0.5.2-windows-x86_64.zip").is_file()


# ---- G5：舊 tag 補傳依該版自己的規則，不支援版本於開頭拒絕並寫明最舊可補傳版本 ----


def _extract_git_tag_tree(tag: str, dest: Path) -> Path:
    """從本 repo 的真實 tag 匯出隔離來源樹（供 G5 驗證 v0.5.0／v0.5.2 實際檔案結構）。"""
    dest.mkdir(parents=True, exist_ok=True)
    archive = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "archive", "--format=tar", tag],
        capture_output=True,
        check=True,
        timeout=30,
    )
    with tarfile.open(fileobj=subprocess.io.BytesIO(archive.stdout) if hasattr(subprocess, "io") else __import__("io").BytesIO(archive.stdout)) as tar:
        tar.extractall(dest, filter="data")
    return dest


def _run_backfill_plan(tag: str, source_root: Path, github_env: Path | None = None) -> subprocess.CompletedProcess[str]:
    cmd = [
        os.environ.get("PYTHON", "python3"),
        str(REPO_ROOT / "scripts/rust/release_assets.py"),
        "backfill-plan",
        "--tag", tag,
        "--source-root", str(source_root),
    ]
    if github_env is not None:
        cmd.extend(["--github-env", str(github_env)])
    return subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, timeout=30, check=False)


@pytest.mark.process_rpc
def test_g5_backfill_rejects_unsupported_older_version_naming_minimum_version(tmp_path: Path) -> None:
    """G5：低於最舊可補傳版本（v0.5.0）的舊 tag 在開頭即拒絕，且錯誤訊息寫明最舊可補傳版本 v0.5.0。"""
    src = tmp_path / "v0.4.1"
    src.mkdir()
    (src / "VERSION").write_text("0.4.1\n", encoding="utf-8")
    res = _run_backfill_plan("v0.4.1", src)
    assert res.returncode == 1, f"v0.4.1 必須被 backfill-plan 拒絕（rc={res.returncode}）：{res.stderr}"
    assert "v0.5.0" in res.stderr, f"拒絕訊息必須寫明最舊可補傳的版本 v0.5.0：{res.stderr}"


@pytest.mark.process_rpc
def test_g5_v050_backfill_uses_own_rules_without_com0com_or_v053_checks(tmp_path: Path) -> None:
    """G5（v0.5.0）：v0.5.0 補傳使用該版自己的建包器（無 com0com、無符號資產、無 0.5.3 授權／引擎檢查），並能完成舊格式上傳核對。"""
    src = _extract_git_tag_tree("v0.5.0", tmp_path / "src-050")
    gh_env = tmp_path / "github_env"
    res = _run_backfill_plan("v0.5.0", src, github_env=gh_env)
    assert res.returncode == 0, res.stdout + res.stderr
    plan = json.loads(res.stdout)
    assert plan["version"] == "0.5.0"
    assert plan["min_backfill_version"] == "0.5.0"
    assert plan["use_source_scripts"] is True
    assert plan["has_com0com"] is False
    assert plan["has_symbols"] is False
    assert plan["has_linux_xz"] is False
    assert plan["requires_v053_checks"] is False
    assert plan["required_linux_assets"] == ["serialwrap-0.5.0-linux-x86_64.tar.gz"]
    assert plan["windows_assets"] == ["serialwrap-0.5.0-windows-x86_64.zip"]
    env_text = gh_env.read_text(encoding="utf-8")
    assert "BACKFILL_HAS_COM0COM=false\n" in env_text
    assert "BACKFILL_HAS_SYMBOLS=false\n" in env_text
    assert "BACKFILL_USE_SOURCE_SCRIPTS=true\n" in env_text

    # 實跑 upload 步驟：v0.5.0 僅有 Linux tar.gz，上傳 Windows zip（不要求 xz 與 debug）。
    up_res, release, _ = _stage_upload_work(
        tmp_path / "up-050",
        version="0.5.0",
        include_linux_gz=True,
        include_linux_xz=False,
        include_linux_debug=False,
        list_linux_gz_row=True,
        list_linux_xz_row=False,
        list_linux_debug_row=False,
    )
    assert up_res.returncode == 0, up_res.stdout + up_res.stderr
    assert (release / "serialwrap-0.5.0-windows-x86_64.zip").is_file()
    assert not (release / "serialwrap-0.5.0-windows-x86_64-debug.zip").exists()


@pytest.mark.process_rpc
def test_g5_v052_backfill_uses_own_rules_without_v053_license_or_symbol_requirements(tmp_path: Path) -> None:
    """G5（v0.5.2）：v0.5.2 沒有 0.5.3 的 THIRD-PARTY-LICENSES-windows.txt，補傳改走該版建包器（含 com0com、無符號與 xz）。"""
    src = _extract_git_tag_tree("v0.5.2", tmp_path / "src-052")
    assert not (src / "packaging/third-party/THIRD-PARTY-LICENSES-windows.txt").exists()
    gh_env = tmp_path / "github_env"
    res = _run_backfill_plan("v0.5.2", src, github_env=gh_env)
    assert res.returncode == 0, res.stdout + res.stderr
    plan = json.loads(res.stdout)
    assert plan["version"] == "0.5.2"
    assert plan["use_source_scripts"] is True
    assert plan["has_com0com"] is True
    assert plan["has_symbols"] is False
    assert plan["has_linux_xz"] is False
    assert plan["requires_v053_checks"] is False
    assert plan["required_linux_assets"] == ["serialwrap-0.5.2-linux-x86_64.tar.gz"]
    assert plan["windows_assets"] == ["serialwrap-0.5.2-windows-x86_64.zip"]
    env_text = gh_env.read_text(encoding="utf-8")
    assert "BACKFILL_HAS_COM0COM=true\n" in env_text
    assert "BACKFILL_HAS_SYMBOLS=false\n" in env_text
    assert "BACKFILL_USE_SOURCE_SCRIPTS=true\n" in env_text

    # 實跑 upload 步驟：v0.5.2 僅有 Linux tar.gz，上傳 Windows zip。
    up_res, release, _ = _stage_upload_work(
        tmp_path / "up-052",
        version="0.5.2",
        include_linux_gz=True,
        include_linux_xz=False,
        include_linux_debug=False,
        list_linux_gz_row=True,
        list_linux_xz_row=False,
        list_linux_debug_row=False,
    )
    assert up_res.returncode == 0, up_res.stdout + up_res.stderr
    assert (release / "serialwrap-0.5.2-windows-x86_64.zip").is_file()
    assert not (release / "serialwrap-0.5.2-windows-x86_64-debug.zip").exists()


@pytest.mark.process_rpc
def test_g5_v053_backfill_enforces_v053_rules_and_workflow_routes_by_backfill_plan(tmp_path: Path) -> None:
    """G5（v0.5.3）：0.5.3 啟用授權、符號與 xz 規則，缺 0.5.3 授權檔在開頭拒絕；workflow 依 backfill-plan 分流。"""
    src = tmp_path / "src-053"
    (src / "packaging" / "com0com").mkdir(parents=True)
    (src / "packaging" / "third-party").mkdir(parents=True)
    (src / "contracts").mkdir(parents=True)
    (src / "VERSION").write_text("0.5.3\n", encoding="utf-8")
    (src / "packaging/com0com/PROVENANCE.json").write_text("{}", encoding="utf-8")
    (src / "contracts/release_manifest.schema.json").write_text("{}", encoding="utf-8")
    # 缺 THIRD-PARTY-LICENSES-windows.txt 時 0.5.3 在開頭就被拒絕
    missing_lic = _run_backfill_plan("v0.5.3", src)
    assert missing_lic.returncode == 1 and "THIRD-PARTY-LICENSES-windows.txt" in missing_lic.stderr

    (src / "packaging/third-party/THIRD-PARTY-LICENSES-windows.txt").write_text("ok\n", encoding="utf-8")
    gh_env = tmp_path / "github_env"
    res = _run_backfill_plan("v0.5.3", src, github_env=gh_env)
    assert res.returncode == 0, res.stdout + res.stderr
    plan = json.loads(res.stdout)
    assert plan["version"] == "0.5.3"
    assert plan["use_source_scripts"] is False
    assert plan["has_com0com"] is True
    assert plan["has_symbols"] is True
    assert plan["has_linux_xz"] is True
    assert plan["requires_v053_checks"] is True
    assert plan["required_linux_assets"] == [
        "serialwrap-0.5.3-linux-x86_64.tar.gz",
        "serialwrap-0.5.3-linux-x86_64.tar.xz",
        "serialwrap-0.5.3-linux-x86_64-debug.tar.gz",
    ]
    assert plan["windows_assets"] == [
        "serialwrap-0.5.3-windows-x86_64.zip",
        "serialwrap-0.5.3-windows-x86_64-debug.zip",
        "serialwrap-share-0.5.3.ps1",
    ]

    # 驗證 release.yml 確實呼叫 backfill-plan 並依版本結果分流 com0com、建包器與 smoke 腳本。
    verify_run = _win_step("verify-version")["run"]
    assert "backfill-plan" in verify_run
    com0com_step = _win_step("download-com0com")
    assert "BACKFILL_HAS_COM0COM" in str(com0com_step.get("if", ""))
    # 建包器與 smoke 的版本分流由 backfill-argv 執行（逐版 argv 見 test_g5_backfill_argv_*）；此處核對 workflow 確實呼叫它。
    assert "backfill-run --kind build" in _win_step("mkbundle")["run"]
    assert "backfill-run --kind smoke" in _win_step("smoke")["run"]


# ---- G5（第 2 輪）：workflow 實際執行的建包器、smoke 與最終 argv 由可執行步驟決定並逐版驗證 ----


def _backfill_argv(kind: str, tag: str, src: Path, repo_root: Path, **extra: str) -> list[str]:
    cmd = [
        os.environ.get("PYTHON", "python3"),
        str(REPO_ROOT / "scripts/rust/release_assets.py"),
        "backfill-argv", "--kind", kind, "--tag", tag,
        "--source-root", str(src), "--repo-root", str(repo_root),
    ]
    for key, value in extra.items():
        cmd.extend([f"--{key.replace('_', '-')}", value])
    res = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, timeout=30, check=False)
    assert res.returncode == 0, res.stdout + res.stderr
    return res.stdout.splitlines()


def _stage_053_source(tmp_path: Path) -> Path:
    src = tmp_path / "src-053"
    (src / "packaging" / "com0com").mkdir(parents=True)
    (src / "packaging" / "third-party").mkdir(parents=True)
    (src / "contracts").mkdir(parents=True)
    (src / "VERSION").write_text("0.5.3\n", encoding="utf-8")
    (src / "packaging/com0com/PROVENANCE.json").write_text("{}", encoding="utf-8")
    (src / "contracts/release_manifest.schema.json").write_text("{}", encoding="utf-8")
    (src / "packaging/third-party/THIRD-PARTY-LICENSES-windows.txt").write_text("ok\n", encoding="utf-8")
    return src


@pytest.mark.process_rpc
@pytest.mark.parametrize(
    ("tag", "has_com0com", "has_symbols"),
    [("v0.5.0", False, False), ("v0.5.2", True, False), ("v0.5.3", True, True)],
)
def test_g5_backfill_argv_selects_builder_smoke_and_full_argv_per_version(tmp_path: Path, tag: str, has_com0com: bool, has_symbols: bool) -> None:
    """G5（第 2 輪）：0.5.0／0.5.2／0.5.3 各自攔下建包器、imports 檢查與 smoke 的最終 argv，逐項核對腳本路徑與完整參數。"""
    src = _stage_053_source(tmp_path) if tag == "v0.5.3" else _extract_git_tag_tree(tag, tmp_path / f"src-{tag}")
    repo = tmp_path / "repo-checkout"
    version = tag[1:]
    use_source = not has_symbols
    scripts = (src if use_source else repo) / "scripts" / "rust"
    out, zip_path = str(tmp_path / "bundle" / f"serialwrap-{version}-windows-x86_64"), "dist/b.zip"

    build = _backfill_argv(
        "build", tag, src, repo, out=out, com0com_zip="C:/c0c.zip", zip_path=zip_path,
        symbols_out=out + "-debug", symbols_zip_path="dist/b-debug.zip",
    )
    expected = [
        "pwsh", "-NoProfile", "-File", str(scripts / "mkbundle-windows.ps1"),
        "-Stage", "2", "-Out", out, "-SourceRoot", str(src), "-HostPython", "python",
    ]
    if has_com0com:
        expected += ["-Com0comZip", "C:/c0c.zip"]
    expected += ["-ZipPath", zip_path]
    if has_symbols:
        expected += ["-SymbolsOut", out + "-debug", "-SymbolsZipPath", "dist/b-debug.zip"]
    assert build == expected

    imports = _backfill_argv("imports", tag, src, repo, out=out)
    assert imports == [
        "python", str(scripts / "check_win_imports.py"),
        str(Path(out) / "bin" / "serialwrap.exe"), str(Path(out) / "bin" / "serialwrapd.exe"),
        *([str(Path(out) / "versions" / version / "bin" / "serialwrap-share.exe")] if has_symbols else []),
    ]
    smoke = _backfill_argv("smoke", tag, src, repo, zip_path=zip_path)
    assert smoke == [
        "pwsh", "-NoProfile", "-File", str(scripts / "smoke-windows-bundle.ps1"),
        "-Zip", zip_path, "-Version", version, "-HostPython", "python", "-SourceRoot", str(src),
    ]
    verify_symbols = _backfill_argv("verify-symbols", tag, src, repo, zip_path=zip_path, symbols_zip_path="dist/b-debug.zip")
    if has_symbols:
        assert verify_symbols == [
            "python", str(repo / "scripts" / "rust" / "release_assets.py"), "verify-symbols", "--platform", "windows",
            "--version", version, "--bundle", zip_path, "--symbols", "dist/b-debug.zip",
        ]
    else:
        assert verify_symbols == []
    share = _backfill_argv("share-script", tag, src, repo, zip_path=zip_path, out=f"dist/serialwrap-share-{version}.ps1")
    if has_symbols:
        assert share == [
            "python", str(repo / "scripts" / "rust" / "release_assets.py"), "share-script",
            "--tag", tag, "--bundle", zip_path, "--out", f"dist/serialwrap-share-{version}.ps1",
        ]
    else:
        assert share == [], "0.5.3 起才有分享端"


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("tag", ["v0.5.0", "v0.5.2", "v0.5.3"])
def test_g5_backfill_run_executes_the_chosen_command_and_returns_its_exit_code(tmp_path: Path, tag: str) -> None:
    """G5：backfill-run 真的執行選出的命令（argv 與 backfill-argv 相同），並原樣傳回結束碼；找不到程式即失敗。"""
    src = _stage_053_source(tmp_path) if tag == "v0.5.3" else _extract_git_tag_tree(tag, tmp_path / f"src-{tag}")
    repo = tmp_path / "repo-checkout"
    fakebin, log = tmp_path / "bin", tmp_path / "calls.log"
    fakebin.mkdir()
    for name in ("pwsh", "python"):
        exe = fakebin / name
        exe.write_text(f'#!/bin/sh\nfor a in "{name}" "$@"; do printf "%s\\n" "$a"; done > "{log}"\nexit "$FAKE_RC"\n', encoding="utf-8")
        exe.chmod(0o755)
    kinds = {
        "build": {"out": str(tmp_path / "o"), "com0com_zip": "c0c.zip", "zip_path": "dist/b.zip", "symbols_out": "s", "symbols_zip_path": "dist/s.zip"},
        "imports": {"out": str(tmp_path / "o")},
        "smoke": {"zip_path": "dist/b.zip"},
        "verify-symbols": {"zip_path": "dist/b.zip", "symbols_zip_path": "dist/s.zip"},
        "share-script": {"zip_path": "dist/b.zip", "out": "dist/share.ps1"},
    }

    def run(kind: str, extra: dict[str, str], *, rc: int, path: str) -> subprocess.CompletedProcess[str]:
        cmd = [sys.executable, str(REPO_ROOT / "scripts/rust/release_assets.py"), "backfill-run", "--kind", kind, "--tag", tag,
               "--source-root", str(src), "--repo-root", str(repo)]
        for key, value in extra.items():
            cmd.extend([f"--{key.replace('_', '-')}", value])
        return subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, timeout=30, check=False,
                              env={**os.environ, "PATH": path, "FAKE_RC": str(rc)})

    for kind, extra in kinds.items():
        expected = _backfill_argv(kind, tag, src, repo, **extra)
        for rc in (0, 7):
            log.unlink(missing_ok=True)
            res = run(kind, extra, rc=rc, path=f"{fakebin}:{os.environ['PATH']}")
            if not expected:
                assert kind in {"verify-symbols", "share-script"} and tag != "v0.5.3"
                assert res.returncode == 0 and not log.exists(), res.stderr
                continue
            assert res.returncode == rc, (kind, res.stdout + res.stderr)
            assert log.read_text(encoding="utf-8").splitlines() == expected, kind
    empty = tmp_path / "empty-path"
    empty.mkdir()
    missing = run("smoke", kinds["smoke"], rc=0, path=str(empty))
    assert missing.returncode != 0 and "找不到要執行的程式" in missing.stdout + missing.stderr


@pytest.mark.memory_only
def test_g5_workflow_build_and_smoke_steps_run_the_argv_chosen_by_backfill_argv() -> None:
    """G5：建包、imports 檢查、smoke 與符號驗證各由一行 backfill-run 選出並執行，下一行就檢查結束碼；不得只選命令（backfill-argv）
    而把執行留給另一行，也不再內嵌版本分支與腳本路徑。"""
    build = _win_step("mkbundle")["run"]
    smoke = _win_step("smoke")["run"]
    for text, kinds in ((build, ("build", "imports", "verify-symbols", "share-script")), (smoke, ("smoke",))):
        lines = [line.strip() for line in text.splitlines()]
        for kind in kinds:
            at = [n for n, line in enumerate(lines) if line.startswith(f"python scripts/rust/release_assets.py backfill-run --kind {kind} ")]
            assert len(at) == 1, (kind, at)
            assert lines[at[0] + 1] == "if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }", kind
        assert "backfill-argv" not in text
        assert "mkbundle-windows.ps1" not in text and "smoke-windows-bundle.ps1" not in text
        assert "BACKFILL_HAS_COM0COM" not in text and "BACKFILL_USE_SOURCE_SCRIPTS" not in text
