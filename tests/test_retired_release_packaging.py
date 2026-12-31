"""Python daemon 退役後的發布包（Stage 3）：建包、資產驗證與 release workflow 依退役 metadata 選擇形狀。

`packaging/python_daemon_retirement.json` 的 `retired` 是唯一開關。本檔一律以暫存來源樹提供 metadata，
不依賴 repo 目前的值，也不需要 cargo、PowerShell 或 docker。規則表（wheel／exe 與公開時機兩列的測試在 test_release_rc_workflow.py，
install.sh 的 python3.12 與舊 pipx 移除在 test_install_sh.py，其餘對應下面的測試）：

| 檢查點                      | retired:false                     | retired:true                                   |
|-----------------------------|-----------------------------------|------------------------------------------------|
| 發布的 stage                | 2                                 | 3                                              |
| 正式建包守門                | 1／2 可、3 為不可發布的候選       | 只有 3                                         |
| manifest state_schema       | python-state-v0                   | python-state-v0（同一來源）                    |
| Windows 版本根              | 含 py\\（isolation、._pth）        | 不得有 py\\，資產在 assets\\                     |
| release 資產驗證            | 只收 rust-2                       | 只收 stage 3＋退役標記，且不得含 py/           |
| Linux smoke／容器           | pyvenv.cfg、裝 python3.12 的容器  | 無 py/＋標記、沒有 Python 的容器由 install.sh 安裝 |
| wheel／兩個 PyInstaller exe  | 建置並發布（三檔缺一即失敗）      | 不建置；草稿上出現即失敗                       |
| 驗證通過後                  | 自動公開                          | 停在草稿，待擁有者手動公開                     |
| 補傳舊 tag                  | 看目標 tag 的來源樹，不看觸發 ref | 同左                                           |
"""
from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import zipfile
from collections.abc import Callable
from pathlib import Path
from typing import Any

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts" / "rust"))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import extract_com0com  # noqa: E402
import mkbundle_windows  # noqa: E402
import release_assets  # noqa: E402
from release_manifest_fakes import linux_manifest, windows_manifest  # noqa: E402
from release_symbol_fakes import write_linux_pair, write_windows_pair  # noqa: E402

pytestmark = [pytest.mark.posix_only]

COMMIT = "a" * 40
VERSION = "1.0.0"
MARKER = {"python_daemon": "removed"}
STAGE_LABEL = {"2": "rust-2", "3": "3"}
RETIRED_DAEMON_KEYS = {
    "implementation", "version", "git_revision", "launcher", "code_fingerprint", "state_schema",
}
ASSETS = ROOT / "sw_core" / "assets"
COM0COM_FIXTURE = ROOT / "crates" / "sw-cli" / "tests" / "fixtures" / "com0com-component" / "optional" / "com0com"
HELPER = ROOT / "scripts" / "rust" / "mkbundle_windows.py"
RELEASE_ASSETS = ROOT / "scripts" / "rust" / "release_assets.py"


def _source(root: Path, retired: Any, *, version: str = VERSION) -> Path:
    """只含 VERSION 與退役 metadata 的來源樹；`retired=None` 表示沒有 metadata 檔。"""
    (root / "packaging").mkdir(parents=True)
    (root / "VERSION").write_text(f"{version}\n", encoding="utf-8")
    if retired is not None:
        (root / "packaging" / "python_daemon_retirement.json").write_text(
            json.dumps({"retired": retired}), encoding="utf-8"
        )
    return root


def _bundle(root: Path, platform: str, stage: str) -> Path:
    name = f"serialwrap-{VERSION}-{platform}-x86_64"
    vdir = root / name / "versions" / VERSION
    (vdir / "bin").mkdir(parents=True)
    if platform == "linux":
        write_linux_pair(vdir, root / f"{name}-debug", ("serialwrap", "serialwrapd", "serialwrap-share-client"), VERSION)
        manifest = linux_manifest(vdir, version=VERSION, revision=COMMIT, stage=stage)
    else:
        write_windows_pair(
            vdir, root / f"{name}-debug",
            ("serialwrap.exe", "serialwrapd.exe", "serialwrap-share.exe", "sw-com0com-helper.exe"), VERSION,
        )
        component = vdir / "optional" / "com0com"
        shutil.copytree(COM0COM_FIXTURE, component)
        for payload in extract_com0com.REQUIRED_FILES:
            (component / payload).write_bytes(f"fixture-payload:{payload}".encode("ascii"))
        manifest = windows_manifest(vdir, version=VERSION, revision=COMMIT, com0com=True, stage=stage)
    (vdir / "release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    return root / name


def _prepare(tmp_path: Path, *, retired: Any, stage: str, mutate: Callable[[str, Path], None] | None = None) -> dict[str, Any]:
    """走正式的 RC 封裝＋驗證；`mutate(platform, 版本根)` 在封裝前改壞來源包。"""
    bundles = {platform: _bundle(tmp_path / "input", platform, stage) for platform in ("linux", "windows")}
    if mutate is not None:
        for platform, bundle in bundles.items():
            mutate(platform, bundle / "versions" / VERSION)
    guide = tmp_path / "guide.md"
    guide.write_text("試裝說明\n", encoding="utf-8")
    return release_assets.prepare_rc_assets(
        tag=f"v{VERSION}-rc.1", version_file=_source(tmp_path / "source", retired) / "VERSION", tag_commit=COMMIT,
        linux_bundle=bundles["linux"], windows_bundle=bundles["windows"],
        linux_symbols=bundles["linux"].with_name(bundles["linux"].name + "-debug"),
        windows_symbols=bundles["windows"].with_name(bundles["windows"].name + "-debug"),
        guide=guide, out_dir=tmp_path / "assets",
    )


def _edit_manifest(vdir: Path, change: Callable[[dict[str, Any]], Any]) -> None:
    path = vdir / "release-manifest.json"
    manifest = json.loads(path.read_text(encoding="utf-8"))
    change(manifest)
    path.write_text(json.dumps(manifest), encoding="utf-8")


def _run(*argv: str | Path, cwd: Path = ROOT) -> subprocess.CompletedProcess[str]:
    return subprocess.run([str(item) for item in argv], cwd=cwd, capture_output=True, text=True, timeout=60, check=False)


# ---------------------------------------------------------------- 兩平台的退役 manifest


@pytest.mark.memory_only
@pytest.mark.parametrize("platform", ["linux", "windows"])
def test_retired_manifest_has_marker_state_schema_and_no_python_fields(tmp_path: Path, platform: str) -> None:
    """缺 state_schema 時，既有安裝的 `serialwrap setup` 會以 state_schema_incompatible 拒絕升級。"""
    import jsonschema

    manifests = {}
    for stage in ("2", "3"):
        bundle = _bundle(tmp_path / stage, platform, stage)
        manifests[stage] = json.loads(
            (bundle / "versions" / VERSION / "release-manifest.json").read_text(encoding="utf-8")
        )
    schema = json.loads((ROOT / "contracts" / "release_manifest.schema.json").read_text(encoding="utf-8"))
    for manifest in manifests.values():
        jsonschema.validators.validator_for(schema)(schema).validate(manifest)
    active, retired = manifests["2"], manifests["3"]
    assert active["stage"] == "rust-2" and "retirement" not in active
    assert retired["stage"] == "3" and retired["retirement"] == MARKER and "dev_build" not in retired
    assert "python_cli_delegate" not in retired["components"]
    daemon = retired["components"]["daemon"]
    assert set(daemon) == RETIRED_DAEMON_KEYS
    assert daemon["state_schema"] == active["components"]["daemon"]["state_schema"] == "python-state-v0"
    # 退役只拿掉 Python 相關欄位，其餘元件不變（Windows 的 com0com 與兩平台的分享端照舊）。
    for name in set(active["components"]) - {"daemon", "python_cli_delegate"}:
        assert retired["components"][name] == active["components"][name], name


# ---------------------------------------------------------------- 發布 stage 的唯一來源


@pytest.mark.process_rpc
@pytest.mark.parametrize(("retired", "stage"), [(False, "2"), (True, "3")])
def test_bundle_stage_follows_retirement_metadata(tmp_path: Path, retired: bool, stage: str) -> None:
    source = _source(tmp_path / "src", retired)
    output = tmp_path / "github_output"
    result = _run(sys.executable, RELEASE_ASSETS, "bundle-stage", "--source-root", source, "--github-output", output, cwd=tmp_path)
    assert result.returncode == 0, result.stderr
    assert result.stdout == f"{stage}\n"
    assert output.read_text(encoding="utf-8") == f"stage={stage}\n"


@pytest.mark.memory_only
@pytest.mark.parametrize(
    ("version", "content", "stage"),
    [
        ("0.5.0", None, "2"),  # v0.5.0 的來源樹還沒有退役 metadata
        ("0.5.4", None, "2"),
        ("1.0.0", None, None),  # 1.0.0 起缺檔不得當成未退役
        ("0.5.4", "not json", None),
        ("0.5.4", '{"retired": "true"}', None),
        ("0.5.4", "{}", None),
    ],
    ids=["v050_absent", "v05x_absent", "v100_absent", "not_json", "retired_not_bool", "retired_missing"],
)
def test_bundle_stage_missing_or_invalid_metadata(tmp_path: Path, version: str, content: str | None, stage: str | None) -> None:
    source = _source(tmp_path / "src", None, version=version)
    if content is not None:
        (source / "packaging" / "python_daemon_retirement.json").write_text(content, encoding="utf-8")
    if stage is not None:
        assert release_assets.release_bundle_plan(source)["stage"] == stage
        return
    with pytest.raises(release_assets.ReleaseValidationError, match="python_daemon_retirement"):
        release_assets.release_bundle_plan(source)


@pytest.mark.process_rpc
@pytest.mark.parametrize(
    ("retired", "stage", "allowed"),
    [(False, "1", True), (False, "2", True), (False, "3", True), (True, "1", False), (True, "2", False), (True, "3", True)],
)
def test_windows_build_guard_applies_the_bundle_plan_table(tmp_path: Path, retired: bool, stage: str, allowed: bool) -> None:
    """mkbundle-windows.ps1 以此守門，與 mkbundle.sh 同一張 bundle_plan 表：退役後不得再建舊形狀的正式包。"""
    source = _source(tmp_path / "src", retired)
    result = _run(sys.executable, "-I", "-B", RELEASE_ASSETS, "check-bundle-stage", "--source-root", source, "--stage", stage, cwd=tmp_path)
    assert (result.returncode == 0) is allowed, result.stdout + result.stderr
    if not allowed:
        assert "HARNESS_RETIREMENT_INCONSISTENT" in result.stderr


@pytest.mark.memory_only
@pytest.mark.parametrize(("source_retired", "stage"), [(False, "2"), (None, "2"), (True, "3")])
def test_backfill_stage_comes_from_the_target_source_tree(tmp_path: Path, source_retired: bool | None, stage: str) -> None:
    """補傳 0.5.x 時觸發 ref 可能已退役：stage 只看目標 tag 的來源樹，不看觸發 ref。"""
    version = VERSION if source_retired else "0.5.4"
    source = _source(tmp_path / "src", source_retired, version=version)
    for rel in ("contracts/release_manifest.schema.json", "packaging/com0com/PROVENANCE.json",
                "packaging/third-party/THIRD-PARTY-LICENSES-windows.txt"):
        (source / rel).parent.mkdir(parents=True, exist_ok=True)
        (source / rel).write_text("{}", encoding="utf-8")
    trigger = _source(tmp_path / "trigger", not source_retired)
    plan = release_assets.resolve_backfill_plan(tag=f"v{version}", source_root=source)
    argv = release_assets.backfill_command(
        "build", plan, repo_root=trigger, source_root=source, out=tmp_path / "out", com0com_zip="c0c.zip",
        zip_path="b.zip", symbols_out="s", symbols_zip_path="s.zip",
    )
    assert argv[argv.index("-Stage") + 1] == stage
    assert "-Com0comZip" in argv


# ---------------------------------------------------------------- release 資產驗證


@pytest.mark.process_rpc
@pytest.mark.parametrize("retired", [False, True])
def test_release_assets_accept_only_the_shape_matching_retirement(tmp_path: Path, retired: bool) -> None:
    right, wrong = ("3", "2") if retired else ("2", "3")
    report = _prepare(tmp_path / "right", retired=retired, stage=right)
    assert report["manifest_stages"] == {"linux": STAGE_LABEL[right], "windows": STAGE_LABEL[right]}
    with pytest.raises(release_assets.ReleaseValidationError, match=f"Stage {right}"):
        _prepare(tmp_path / "wrong", retired=retired, stage=wrong)


@pytest.mark.process_rpc
def test_stage2_assets_reject_a_retired_marker(tmp_path: Path) -> None:
    """標籤是 Stage 2、內容卻帶退役標記的混合形狀。"""
    manifest = {
        "bundle_version": VERSION, "stage": "rust-2", "git_revision": "a" * 40, "retirement": MARKER,
        "components": {name: {"implementation": "rust", "version": VERSION} for name in ("cli", "daemon")},
    }
    plan = {"stage": "2", "retirement_applies": False}

    def check() -> None:
        release_assets._validate_manifest(
            json.dumps(manifest).encode(), version=VERSION, tag_commit="a" * 40, source="linux", plan=plan)

    with pytest.raises(release_assets.ReleaseValidationError, match="退役標記"):
        check()
    del manifest["retirement"]
    check()


def _add_python_tree(vdir: Path) -> None:
    (vdir / "py").mkdir()
    (vdir / "py" / "serialwrapd.py").write_text("# daemon\n", encoding="utf-8")


BAD_RETIRED: dict[str, tuple[Callable[[Path], Any], str]] = {
    "py_tree": (_add_python_tree, "py"),
    "marker_missing": (lambda v: _edit_manifest(v, lambda m: m.pop("retirement")), "退役標記"),
    "marker_wrong": (lambda v: _edit_manifest(v, lambda m: m.update(retirement={**MARKER, "x": 1})), "退役標記"),
    "dev_build": (lambda v: _edit_manifest(v, lambda m: m.update(dev_build=False)), "dev_build"),
    "delegate": (lambda v: _edit_manifest(v, lambda m: m["components"].update(python_cli_delegate={})), "python_cli_delegate"),
    "daemon_runtime": (lambda v: _edit_manifest(v, lambda m: m["components"]["daemon"].update(runtime={})), "runtime"),
    "state_schema": (lambda v: _edit_manifest(v, lambda m: m["components"]["daemon"].pop("state_schema")), "state_schema"),
}


@pytest.mark.process_rpc
@pytest.mark.parametrize("platform", ["linux", "windows"])
@pytest.mark.parametrize("defect", sorted(BAD_RETIRED))
def test_release_assets_reject_malformed_retired_bundle(tmp_path: Path, defect: str, platform: str) -> None:
    change, message = BAD_RETIRED[defect]
    with pytest.raises(release_assets.ReleaseValidationError, match=message):
        _prepare(tmp_path, retired=True, stage="3", mutate=lambda name, vdir: change(vdir) if name == platform else None)


@pytest.mark.process_rpc
def test_downloaded_retired_archive_with_python_tree_is_rejected(tmp_path: Path) -> None:
    """發布前重新下載驗證的是 archive 本身；沒有退役 metadata 的封裝步驟也不能讓 py/ 混進去。"""
    bundle = _bundle(tmp_path, "linux", "3")
    _add_python_tree(bundle / "versions" / VERSION)
    archives = release_assets.package_linux_bundle(bundle, tmp_path / "dist")
    plan = release_assets.release_bundle_plan(_source(tmp_path / "src", True))
    for archive in archives:
        with pytest.raises(release_assets.ReleaseValidationError, match="py"):
            release_assets._validate_archive_manifest(archive, "linux", version=VERSION, tag_commit=COMMIT, plan=plan)


# ---------------------------------------------------------------- Windows 退役包的組裝與驗證


def _windows_retired_bundle(tmp_path: Path) -> Path:
    """以正式的 mkbundle_windows.py 子命令組出退役包；只有執行檔與 com0com payload 是替身。"""
    root = _bundle(tmp_path, "windows", "3")
    vdir = root / "versions" / VERSION
    (vdir / "release-manifest.json").unlink()
    shutil.copyfile(ROOT / "packaging" / "third-party" / "THIRD-PARTY-LICENSES-windows.txt", vdir / "THIRD-PARTY-LICENSES.txt")
    (root / "bin").mkdir()
    for name in ("serialwrap.exe", "serialwrapd.exe"):
        shutil.copyfile(vdir / "bin" / name, root / "bin" / name)
    (root / "bin" / "current-release.json").write_text(
        json.dumps({"bundle_version": VERSION, "dir": f"versions/{VERSION}"}), encoding="utf-8"
    )
    common = ("--version-dir", vdir, "--source-root", ROOT)
    assets = _run(sys.executable, "-I", "-B", HELPER, "retired-assets", *common)
    assert assets.returncode == 0, assets.stderr
    manifest = _run(
        sys.executable, "-I", "-B", HELPER, "manifest", *common, "--version", VERSION, "--git-revision", COMMIT,
        "--contract-revision", "c" * 40, "--stage", "3",
        "--expected-fingerprint", mkbundle_windows.rust_daemon_fingerprint(vdir / "bin" / "serialwrapd.exe"),
        "--com0com-dir", vdir / "optional" / "com0com", "--com0com-helper", vdir / "bin" / "sw-com0com-helper.exe",
    )
    assert manifest.returncode == 0, manifest.stderr
    return root


def _validate_windows(root: Path) -> subprocess.CompletedProcess[str]:
    return _run(
        sys.executable, "-I", "-B", HELPER, "validate", "--bundle-root", root, "--source-root", ROOT,
        "--version", VERSION, "--require-com0com",
    )


@pytest.mark.process_rpc
def test_windows_retired_bundle_builds_validates_and_zips_without_python(tmp_path: Path) -> None:
    root = _windows_retired_bundle(tmp_path)
    vdir = root / "versions" / VERSION
    checked = _validate_windows(root)
    assert checked.returncode == 0, checked.stderr
    # Rust 端讀取的退役路徑（crates/sw-cli/src/pairing.rs 的 RETIRED_*）；位元組與來源相同。
    pairing = (ROOT / "crates" / "sw-cli" / "src" / "pairing.rs").read_text(encoding="utf-8")
    for rel in ("assets/skill/SKILL.md", "assets/skill/SKILL_WINDOWS.md"):
        assert f'"{rel}"' in pairing
        assert (vdir / rel).read_bytes() == (ASSETS / Path(rel).relative_to("assets")).read_bytes()
    assert '"assets/profiles"' in pairing
    shipped = {p.relative_to(vdir / "assets" / "profiles").as_posix() for p in (vdir / "assets" / "profiles").rglob("*") if p.is_file()}
    assert shipped == {
        p.relative_to(ASSETS / "profiles").as_posix()
        for p in (ASSETS / "profiles").rglob("*") if p.is_file() and "__pycache__" not in p.parts and p.suffix != ".pyc"
    }
    manifest = json.loads((vdir / "release-manifest.json").read_text(encoding="utf-8"))
    assert manifest["stage"] == "3" and manifest["retirement"] == MARKER
    assert set(manifest["components"]) == {"cli", "daemon", "assets", "supervisor", "com0com", "share"}

    archive = tmp_path / "out.zip"
    zipped = _run(sys.executable, "-I", "-B", HELPER, "zip", "--bundle-root", root, "--output", archive)
    assert zipped.returncode == 0, zipped.stderr
    with zipfile.ZipFile(archive) as handle:
        names = handle.namelist()
    prefix = f"{root.name}/versions/{VERSION}/"
    assert f"{prefix}assets/skill/SKILL_WINDOWS.md" in names
    assert not [name for name in names if "/py/" in name or name.endswith((".py", ".pyd", "python.exe"))]


def _resum(vdir: Path) -> None:
    """重算內層 SHA256SUMS，讓案例只因退役規則失敗，不是因為清單過期。"""
    rows = sorted(
        (path.relative_to(vdir).as_posix(), mkbundle_windows.sha256_file(path))
        for path in vdir.rglob("*") if path.is_file() and path.name not in {"release-manifest.json", "SHA256SUMS"}
    )
    (vdir / "SHA256SUMS").write_text("".join(f"{digest}  {rel}\n" for rel, digest in rows), encoding="utf-8")


BAD_WINDOWS: dict[str, tuple[Callable[[Path], Any], str]] = {
    "py_tree": (_add_python_tree, "py"),
    "py_tree_at_root": (lambda v: _add_python_tree(v.parents[1]), "py"),
    "state_schema": (lambda v: _edit_manifest(v, lambda m: m["components"]["daemon"].pop("state_schema")), "state_schema"),
    "skill_missing": (lambda v: (v / "assets/skill/SKILL_WINDOWS.md").unlink(), "assets/skill/SKILL_WINDOWS.md"),
    "skill_changed": (lambda v: (v / "assets/skill/SKILL.md").write_text("x", encoding="utf-8"), "assets/skill/SKILL.md"),
    "profile_added": (lambda v: (v / "assets/profiles/extra.yaml").write_text("x", encoding="utf-8"), "assets/profiles"),
    "marker_missing": (lambda v: _edit_manifest(v, lambda m: m.pop("retirement")), "retirement"),
    "dev_build": (lambda v: _edit_manifest(v, lambda m: m.update(dev_build=True)), "dev_build"),
    "fingerprint": (
        lambda v: _edit_manifest(v, lambda m: m["components"]["daemon"].update(code_fingerprint="0" * 12)), "code_fingerprint",
    ),
}


@pytest.mark.process_rpc
@pytest.mark.parametrize("defect", sorted(BAD_WINDOWS))
def test_windows_validate_rejects_malformed_retired_bundle(tmp_path: Path, defect: str) -> None:
    root = _windows_retired_bundle(tmp_path)
    vdir = root / "versions" / VERSION
    change, message = BAD_WINDOWS[defect]
    change(vdir)
    _resum(vdir)
    checked = _validate_windows(root)
    assert checked.returncode == 1
    lines = checked.stderr.splitlines()
    assert lines and all(message in line for line in lines), checked.stderr


def _ps1(name: str) -> str:
    """去掉說明區塊與整行註解的 PowerShell 內容。"""
    text = (ROOT / "scripts" / "rust" / name).read_text(encoding="utf-8-sig")
    text = re.sub(r"<#.*?#>", "", text, flags=re.S)
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


def _ps1_block(code: str, opening: str) -> str:
    """回傳 `opening`（以 `{` 結尾）之後到對應 `}` 的內容。"""
    assert code.count(opening) == 1, opening
    start = code.index(opening) + len(opening)
    depth = 1
    for offset, char in enumerate(code[start:]):
        depth += (char == "{") - (char == "}")
        if depth == 0:
            return code[start:start + offset]
    raise AssertionError(f"區塊沒有結尾：{opening}")


@pytest.mark.memory_only
def test_windows_builder_keeps_every_python_step_out_of_stage3() -> None:
    code = _ps1("mkbundle-windows.ps1")
    assert "[ValidateSet(1, 2, 3)][int]$Stage" in code
    guard = code.index("'check-bundle-stage'")
    assert guard < min(code.index(word) for word in ("Remove-Item", "New-Item", "Set-Content")), "守門必須早於任何刪除或寫入"
    python_only = _ps1_block(code, "if ($Stage -ne 3) {")
    outside = code.replace(python_only, "")
    for step in ("python.org", "Expand-Archive", "'pip', 'install'", "robocopy", "'isolation'", "$PyDir", "._pth"):
        assert step in python_only, step
        assert step not in outside, f"{step} 不得在 Stage 3 執行"
    assert "'retired-assets'" in outside
    # Stage 3 沒有 bundle Python：manifest 由建置機的 Python 產生；其他 stage 不變。
    assert "$manifestPython = if ($Stage -eq 3) { $HostPython } else { $PyExe }" in outside
    assert "Invoke-Native $manifestPython $manifestArgs" in outside
    # Rust daemon 的剝除與指紋在 Stage 2、3 相同，不得再有只認 2 的分支。
    assert "$Stage -eq 2" not in code
    assert code.count("$Stage -ge 2") == 2


@pytest.mark.memory_only
def test_windows_smoke_replaces_runtime_isolation_for_retired_bundle() -> None:
    code = _ps1("smoke-windows-bundle.ps1")
    retired = _ps1_block(code, "if ($retired) {")
    assert "'py'" in retired and "Fail" in retired and "isolation" not in retired
    assert code.count("isolation --py-dir") == 1
    assert code.index("if ($retired) {") < code.index("isolation --py-dir")


# ---------------------------------------------------------------- release.yml 的 Linux job


def _linux_steps() -> dict[str, dict[str, Any]]:
    workflow = yaml.safe_load((ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8"))
    return {step["id"]: step for step in workflow["jobs"]["publish-linux-bundle"]["steps"] if "id" in step}


def _run_step(step: dict[str, Any], cwd: Path, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", step["run"]], cwd=cwd,
        env={"PATH": os.environ["PATH"], "LC_ALL": "C.UTF-8", **env}, capture_output=True, text=True, timeout=120, check=False,
    )


@pytest.mark.memory_only
def test_release_workflow_selects_stage_once_and_gates_container_smoke() -> None:
    steps = _linux_steps()
    order = list(steps)
    # 全流程只在 classify-tag 判定一次（見 test_release_rc_workflow.py 的 test_python_assets_are_built_only_before_retirement）。
    assert "classify-tag" in yaml.safe_load(
        (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")
    )["jobs"]["publish-linux-bundle"]["needs"]
    output = "${{ needs.classify-tag.outputs.bundle_stage }}"
    for name in ("mkbundle", "smoke"):
        assert steps[name]["env"]["BUNDLE_STAGE"] == output, name
    assert '--release-bundle --stage "$BUNDLE_STAGE" ' in steps["mkbundle"]["run"]
    # 兩個容器 smoke 恰好跑一個，且都在上傳之前。
    assert steps["container-smoke"]["if"] == "${{ needs.classify-tag.outputs.bundle_stage != '3' }}"
    assert steps["container-smoke-retired"]["if"] == "${{ needs.classify-tag.outputs.bundle_stage == '3' }}"
    assert order.index("container-smoke-retired") < order.index("upload")


@pytest.mark.memory_only
def test_retired_container_smoke_installs_without_python() -> None:
    run = _linux_steps()["container-smoke-retired"]["run"]
    assert "docker build" not in run and "apt-get" not in run
    base = re.findall(r"ubuntu:24\.04@sha256:[0-9a-f]{64}", (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"))
    assert len(base) == 2 and len(set(base)) == 1, "兩個容器 smoke 必須用同一份 ubuntu:24.04"
    for needle in (
        "--network none", '-v "$root:/opt/serialwrap:ro"', '-v "$PWD/install.sh:/opt/install.sh:ro"',
        "command -v python3", "/opt/install.sh --bundle /opt/serialwrap -- --on-demand", "--version",
        "daemon start", "daemon status", "daemon stop", "container smoke passed",
    ):
        assert needle in run, needle
    for forbidden in ("/dev/tty", "--device", "--privileged"):
        assert forbidden not in run


@pytest.mark.process_rpc
@pytest.mark.parametrize(
    ("script", "ok"),
    [(f'echo "container smoke passed for serialwrap-{VERSION}"; exit 0', True), ("exit 0", False), ("exit 7", False)],
    ids=["pass", "no_pass_marker", "container_fails"],
)
def test_retired_container_smoke_step_judges_docker_result(tmp_path: Path, script: str, ok: bool) -> None:
    fake = tmp_path / "bin" / "docker"
    fake.parent.mkdir()
    fake.write_text(f"#!/bin/bash\ncat > /dev/null\n{script}\n", encoding="utf-8")
    fake.chmod(0o755)
    result = _run_step(
        _linux_steps()["container-smoke-retired"], tmp_path,
        {"VERSION": VERSION, "RUNNER_TEMP": str(tmp_path), "PATH": f"{fake.parent}{os.pathsep}{os.environ['PATH']}"},
    )
    assert (result.returncode == 0) is ok, result.stdout + result.stderr


def _smoke(tmp_path: Path, stage: str, mutate: Callable[[Path], Any] | None = None) -> subprocess.CompletedProcess[str]:
    """真實執行 package＋smoke 步驟；CLI 是只回答 --version／--help 的替身。"""
    env = {"VERSION": VERSION, "RUNNER_TEMP": str(tmp_path / "runner"), "BUNDLE_STAGE": stage}
    root = _bundle(tmp_path / "runner" / "bundle", "linux", "3")
    vdir = root / "versions" / VERSION
    cli = vdir / "bin" / "serialwrap"
    cli.write_text(f'#!/bin/sh\ncase "$1" in --version) echo "serialwrap {VERSION}";; --help) ;; *) exit 2;; esac\n', encoding="utf-8")
    for name in ("serialwrap", "serialwrapd"):
        (vdir / "bin" / name).chmod(0o755)
    (root / "bin").mkdir()
    (root / "bin" / "serialwrap").symlink_to(f"../versions/{VERSION}/bin/serialwrap")
    if mutate is not None:
        mutate(vdir)
    _resum(vdir)
    work = tmp_path / "work"
    shutil.copytree(ROOT / "scripts" / "rust", work / "scripts" / "rust", ignore=shutil.ignore_patterns("__pycache__"))
    steps = _linux_steps()
    packaged = _run_step(steps["package"], work, env)
    assert packaged.returncode == 0, packaged.stdout + packaged.stderr
    return _run_step(steps["smoke"], work, env)


@pytest.mark.process_rpc
@pytest.mark.parametrize(
    ("stage", "mutate", "message"),
    [
        ("3", None, None),
        ("3", _add_python_tree, "py/"),
        ("3", BAD_RETIRED["marker_missing"][0], "retired"),
        # 選了 Stage 2 卻拿到退役包：仍走 Python runtime 檢查而失敗，不會被當成通過。
        ("2", None, "pyvenv.cfg"),
        ("", None, "pyvenv.cfg"),
    ],
    ids=["ok", "py_tree", "marker_missing", "stage2_selected", "stage_unset"],
)
def test_linux_smoke_step_checks_the_selected_shape(
    tmp_path: Path, stage: str, mutate: Callable[[Path], Any] | None, message: str | None
) -> None:
    result = _smoke(tmp_path, stage, mutate)
    if message is None:
        assert result.returncode == 0, result.stdout + result.stderr
    else:
        assert result.returncode != 0 and message in result.stdout + result.stderr
