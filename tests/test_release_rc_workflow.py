"""Stage 2 RC／正式版資產驗證回歸測試。"""
from __future__ import annotations

import json
import hashlib
import io
import lzma
import os
import shutil
import subprocess
import sys
import tarfile
import time
import zipfile
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts" / "rust"))

import release_assets  # noqa: E402
import com0com_digest  # noqa: E402
import extract_com0com  # noqa: E402

sys.path.insert(0, str(Path(__file__).resolve().parent))
from release_manifest_fakes import linux_manifest, windows_manifest  # noqa: E402
from release_symbol_fakes import write_linux_pair, write_windows_pair  # noqa: E402

pytestmark = [pytest.mark.posix_only]
# 目前版本取自 repo 的 VERSION；release_assets 以同一檔核對 tag，升版時不必改本檔。
VERSION = (ROOT / "VERSION").read_text(encoding="utf-8").strip()
COMMIT = "a" * 40
COM0COM_FIXTURE = ROOT / "crates" / "sw-cli" / "tests" / "fixtures" / "com0com-component" / "optional" / "com0com"


def _symbols_dir(bundle: Path) -> Path:
    """`_bundle` 把剝除後執行檔的符號檔放在 bundle 旁的 `<bundle>-debug`（與 mkbundle 的預設位置相同）。"""
    return bundle.with_name(bundle.name + "-debug")


def _bundle(root: Path, platform: str, *, stage: str = "rust-2", revision: str = COMMIT, version: str = VERSION) -> Path:
    name = f"serialwrap-{version}-{platform}-x86_64"
    version_root = root / name / "versions" / version
    (version_root / "bin").mkdir(parents=True)
    # v053 S3：版本根的執行檔是剝除後的假 ELF／PE，符號檔與 SYMBOLS.json 另放在 bundle 旁。
    if platform == "linux":
        write_linux_pair(version_root, root / f"{name}-debug", ("serialwrap", "serialwrapd", "serialwrap-share-client"), version)
        manifest = linux_manifest(version_root, version=version, revision=revision, stage="3" if stage == "3" else "2")
    else:
        write_windows_pair(
            version_root, root / f"{name}-debug",
            ("serialwrap.exe", "serialwrapd.exe", "serialwrap-share.exe", "sw-com0com-helper.exe"), version,
        )
        component_dir = version_root / "optional" / "com0com"
        shutil.copytree(COM0COM_FIXTURE, component_dir)
        for payload_name in extract_com0com.REQUIRED_FILES:
            (component_dir / payload_name).write_bytes(f"fixture-payload:{payload_name}".encode("ascii"))
        manifest = windows_manifest(version_root, version=version, revision=revision, com0com=True, stage="3" if stage == "3" else "2")
    # 測拒收時才會與正式產生的值不同。
    manifest["stage"] = stage
    (version_root / "release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    root_bin = root / name / "bin"
    root_bin.mkdir()
    if platform == "linux":
        (root_bin / "serialwrap").symlink_to(f"../versions/{version}/bin/serialwrap")
        (root_bin / "serialwrapd").symlink_to(f"../versions/{version}/bin/serialwrapd")
    else:
        shutil.copyfile(version_root / "bin" / "serialwrap.exe", root_bin / "serialwrap.exe")
        shutil.copyfile(version_root / "bin" / "serialwrapd.exe", root_bin / "serialwrapd.exe")
        (root_bin / "current-release.json").write_text(
            json.dumps({"bundle_version": version, "dir": f"versions/{version}"}), encoding="utf-8"
        )
    return root / name


def _write_retirement(source_root: Path, *, retired: bool) -> None:
    """來源樹的退役 metadata；測試自帶一份，不隨 repo 目前的開關變動。"""
    (source_root / "packaging").mkdir(exist_ok=True)
    (source_root / "packaging" / "python_daemon_retirement.json").write_text(json.dumps({"retired": retired}), encoding="utf-8")


def _stage2_source(tmp_path: Path) -> Path:
    """退役前（Stage 2）的來源樹：版本沿用 repo，退役 metadata 自帶 ``retired: false``；回傳其 VERSION。

    以 Stage 2 假安裝包驗證規則的測試用它，結果不隨 repo 目前的退役開關改變。
    """
    root = tmp_path / "stage2-source"
    root.mkdir(parents=True, exist_ok=True)
    (root / "VERSION").write_text(f"{VERSION}\n", encoding="utf-8")
    _write_retirement(root, retired=False)
    return root / "VERSION"


def _assets(
    tmp_path: Path, *, stage: str = "rust-2", revision: str = COMMIT, version: str = VERSION, tag_commit: str | None = None
) -> Path:
    effective_commit = COMMIT if tag_commit is None else tag_commit
    linux = _bundle(tmp_path / "input", "linux", stage=stage, revision=revision, version=version)
    windows = _bundle(tmp_path / "input", "windows", stage=stage, revision=revision, version=version)
    guide = tmp_path / "guide.md"
    guide.write_text("試裝說明\n", encoding="utf-8")
    version_file = tmp_path / "VERSION"
    version_file.write_text(f"{version}\n", encoding="utf-8")
    _write_retirement(tmp_path, retired=stage == "3")
    out = tmp_path / "assets"
    release_assets.prepare_rc_assets(
        tag=f"v{version}-rc.1",
        version_file=version_file,
        tag_commit=effective_commit,
        linux_bundle=linux,
        windows_bundle=windows,
        linux_symbols=_symbols_dir(linux),
        windows_symbols=_symbols_dir(windows),
        guide=guide,
        out_dir=out,
    )
    return out


# parse_tag 是純格式解析、不讀 VERSION，故以下兩支用固定的範例版本。
# 參數化 nodeid（例如 `[v0.5.0-rc.1-rc-1]`）已凍結在 L1 lock（p7_gate／s21_gate），
# 不得隨 repo 的 VERSION 變動，否則升版後凍結 nodeid 收集不到。
PARSER_SAMPLE_VERSION = "0.5.0"


@pytest.mark.memory_only
@pytest.mark.parametrize(
    ("tag", "kind", "rc_number"),
    [
        (f"v{PARSER_SAMPLE_VERSION}", "release", None),
        (f"v{PARSER_SAMPLE_VERSION}-rc.1", "rc", 1),
        (f"v{PARSER_SAMPLE_VERSION}-rc.27", "rc", 27),
    ],
)
def test_tag_parser_accepts_release_and_rc_tags(tag: str, kind: str, rc_number: int | None) -> None:
    parsed = release_assets.parse_tag(tag)
    assert (parsed.kind, parsed.version, parsed.rc_number) == (kind, PARSER_SAMPLE_VERSION, rc_number)


@pytest.mark.memory_only
@pytest.mark.parametrize(
    "tag",
    [
        f"{PARSER_SAMPLE_VERSION}",
        f"v{PARSER_SAMPLE_VERSION}-rc.0",
        f"v{PARSER_SAMPLE_VERSION}-rc.01",
        f"v{PARSER_SAMPLE_VERSION}-rc.x",
        f"v{PARSER_SAMPLE_VERSION}-beta.1",
    ],
)
def test_tag_parser_rejects_non_release_tag_forms(tag: str) -> None:
    with pytest.raises(release_assets.ReleaseValidationError):
        release_assets.parse_tag(tag)


@pytest.mark.memory_only
def test_rc_tag_must_match_repository_version(tmp_path: Path) -> None:
    version_file = tmp_path / "VERSION"
    mismatched = "9.9.9" if VERSION != "9.9.9" else "9.9.8"
    version_file.write_text(f"{mismatched}\n", encoding="utf-8")
    with pytest.raises(release_assets.ReleaseValidationError, match="VERSION"):
        release_assets.check_tag_version(f"v{VERSION}-rc.1", version_file)


@pytest.mark.memory_only
def test_prepared_rc_assets_include_stage2_bundles_guide_and_matching_sums(tmp_path: Path) -> None:
    assets = _assets(tmp_path)
    report = release_assets.validate_assets(
        tag=f"v{VERSION}-rc.1", version_file=_stage2_source(tmp_path), tag_commit=COMMIT, assets_dir=assets
    )
    assert report["kind"] == "rc"
    assert report["version"] == VERSION
    assert report["git_revision"] == COMMIT
    assert set(report["assets"]) == {
        f"serialwrap-{VERSION}-linux-x86_64.tar.gz",
        f"serialwrap-{VERSION}-linux-x86_64.tar.xz",
        f"serialwrap-{VERSION}-windows-x86_64.zip",
        f"serialwrap-{VERSION}-linux-x86_64-debug.tar.gz",
        f"serialwrap-{VERSION}-windows-x86_64-debug.zip",
        f"serialwrap-share-{VERSION}.ps1",
        "RC-INSTALL.md",
    }


@pytest.mark.memory_only
def test_rc_windows_bundle_requires_com0com_and_rechecks_component_hashes(tmp_path: Path) -> None:
    for mutation in ("missing", "component-sha256", "helper-sha256"):
        assets = _assets(tmp_path / mutation)
        windows_name = f"serialwrap-{VERSION}-windows-x86_64.zip"
        windows_path = assets / windows_name
        temp_zip = assets / "windows-mutated.zip"
        manifest_path = f"serialwrap-{VERSION}-windows-x86_64/versions/{VERSION}/release-manifest.json"
        with zipfile.ZipFile(windows_path) as source:
            files = {name: source.read(name) for name in source.namelist()}
        manifest = json.loads(files[manifest_path])
        if mutation == "missing":
            del manifest["components"]["com0com"]
        elif mutation == "component-sha256":
            manifest["components"]["com0com"]["sha256"] = "0" * 64
        else:
            manifest["components"]["com0com"]["helper"]["sha256"] = "1" * 64
        files[manifest_path] = json.dumps(manifest).encode("utf-8")
        with zipfile.ZipFile(temp_zip, "w", compression=zipfile.ZIP_DEFLATED) as target:
            for name, body in files.items():
                target.writestr(name, body)
        temp_zip.replace(windows_path)
        sums_path = assets / "SHA256SUMS"
        rows = sums_path.read_text(encoding="utf-8").splitlines()
        rows = [
            f"{release_assets.sha256_file(windows_path)}  {windows_name}" if row.endswith(f"  {windows_name}") else row
            for row in rows
        ]
        sums_path.write_text("\n".join(rows) + "\n", encoding="utf-8")
        with pytest.raises(release_assets.ReleaseValidationError, match="com0com"):
            release_assets.validate_assets(
                tag=f"v{VERSION}-rc.1", version_file=_stage2_source(tmp_path), tag_commit=COMMIT, assets_dir=assets
            )

    for missing_payload in extract_com0com.REQUIRED_FILES:
        assets = _assets(tmp_path / f"missing-{missing_payload}")
        windows_name = f"serialwrap-{VERSION}-windows-x86_64.zip"
        windows_path = assets / windows_name
        temp_zip = assets / "windows-missing-payload.zip"
        bundle_prefix = f"serialwrap-{VERSION}-windows-x86_64/"
        version_prefix = bundle_prefix + f"versions/{VERSION}/"
        manifest_path = version_prefix + "release-manifest.json"
        internal_sums_path = version_prefix + "SHA256SUMS"
        missing_path = version_prefix + f"optional/com0com/{missing_payload}"
        with zipfile.ZipFile(windows_path) as source:
            files = {name: source.read(name) for name in source.namelist()}
        del files[missing_path]
        manifest = json.loads(files[manifest_path])
        records = [
            (name[len(version_prefix + "optional/com0com/") :], body)
            for name, body in files.items()
            if name.startswith(version_prefix + "optional/com0com/")
        ]
        manifest["components"]["com0com"]["sha256"] = com0com_digest.digest_records(
            "optional/com0com/", records
        )
        files[manifest_path] = json.dumps(manifest).encode("utf-8")
        internal_rows = sorted(
            (
                name[len(version_prefix) :],
                hashlib.sha256(body).hexdigest(),
            )
            for name, body in files.items()
            if name.startswith(version_prefix) and name not in {manifest_path, internal_sums_path}
        )
        files[internal_sums_path] = "".join(f"{digest}  {name}\n" for name, digest in internal_rows).encode("ascii")
        with zipfile.ZipFile(temp_zip, "w", compression=zipfile.ZIP_DEFLATED) as target:
            for name, body in files.items():
                target.writestr(name, body)
        temp_zip.replace(windows_path)
        sums_path = assets / "SHA256SUMS"
        rows = sums_path.read_text(encoding="utf-8").splitlines()
        rows = [
            f"{release_assets.sha256_file(windows_path)}  {windows_name}" if row.endswith(f"  {windows_name}") else row
            for row in rows
        ]
        sums_path.write_text("\n".join(rows) + "\n", encoding="utf-8")
        with pytest.raises(release_assets.ReleaseValidationError) as error:
            release_assets.validate_assets(
                tag=f"v{VERSION}-rc.1", version_file=_stage2_source(tmp_path), tag_commit=COMMIT, assets_dir=assets
            )
        assert "com0com" in str(error.value)
        assert missing_payload in str(error.value)


@pytest.mark.memory_only
def test_rc_asset_sha_mismatch_is_rejected(tmp_path: Path) -> None:
    assets = _assets(tmp_path)
    windows = assets / f"serialwrap-{VERSION}-windows-x86_64.zip"
    windows.write_bytes(windows.read_bytes() + b"tamper")
    with pytest.raises(release_assets.ReleaseValidationError, match="SHA256"):
        release_assets.validate_assets(
            tag=f"v{VERSION}-rc.1", version_file=_stage2_source(tmp_path), tag_commit=COMMIT, assets_dir=assets
        )


@pytest.mark.memory_only
def test_rc_asset_with_non_stage2_manifest_is_rejected(tmp_path: Path) -> None:
    linux = _bundle(tmp_path / "input", "linux", stage="1A")
    windows = _bundle(tmp_path / "input", "windows")
    guide = tmp_path / "guide.md"
    guide.write_text("試裝說明\n", encoding="utf-8")
    with pytest.raises(release_assets.ReleaseValidationError, match="Stage 2"):
        release_assets.prepare_rc_assets(
            tag=f"v{VERSION}-rc.1",
            version_file=_stage2_source(tmp_path),
            tag_commit=COMMIT,
            linux_bundle=linux,
            windows_bundle=windows,
            linux_symbols=_symbols_dir(linux),
            windows_symbols=_symbols_dir(windows),
            guide=guide,
            out_dir=tmp_path / "assets",
        )


@pytest.mark.memory_only
def test_rc_bundle_manifest_must_match_tag_commit(tmp_path: Path) -> None:
    linux = _bundle(tmp_path / "input", "linux", revision="b" * 40)
    windows = _bundle(tmp_path / "input", "windows")
    guide = tmp_path / "guide.md"
    guide.write_text("試裝說明\n", encoding="utf-8")
    with pytest.raises(release_assets.ReleaseValidationError, match="git_revision"):
        release_assets.prepare_rc_assets(
            tag=f"v{VERSION}-rc.1",
            version_file=_stage2_source(tmp_path),
            tag_commit=COMMIT,
            linux_bundle=linux,
            windows_bundle=windows,
            linux_symbols=_symbols_dir(linux),
            windows_symbols=_symbols_dir(windows),
            guide=guide,
            out_dir=tmp_path / "assets",
        )


@pytest.mark.memory_only
def test_promoted_assets_must_keep_the_validated_rc_sha256(tmp_path: Path) -> None:
    rc_assets = _assets(tmp_path)
    guide = tmp_path / "release-install.md"
    guide.write_text("正式版安裝說明\n", encoding="utf-8")
    assets = tmp_path / "formal-assets"
    release_assets.prepare_formal_assets(
        rc_tag=f"v{VERSION}-rc.1", version_file=_stage2_source(tmp_path), rc_commit=COMMIT,
        release_tag=f"v{VERSION}", assets_dir=rc_assets, guide=guide, out_dir=assets,
    )
    linux = assets / f"serialwrap-{VERSION}-linux-x86_64.tar.gz"
    linux.write_bytes(linux.read_bytes() + b"changed after rc verification")
    with pytest.raises(release_assets.ReleaseValidationError, match="SHA256"):
        release_assets.validate_assets(
            tag=f"v{VERSION}", version_file=_stage2_source(tmp_path), tag_commit=COMMIT, assets_dir=assets
        )


@pytest.mark.memory_only
def test_formal_release_can_promote_the_same_verified_rc_assets(tmp_path: Path) -> None:
    assets = _assets(tmp_path)
    bundle_names = {
        f"serialwrap-{VERSION}-linux-x86_64.tar.gz",
        f"serialwrap-{VERSION}-linux-x86_64.tar.xz",
        f"serialwrap-{VERSION}-windows-x86_64.zip",
        f"serialwrap-{VERSION}-linux-x86_64-debug.tar.gz",
        f"serialwrap-{VERSION}-windows-x86_64-debug.zip",
    }
    bundle_bytes = {name: (assets / name).read_bytes() for name in bundle_names}
    guide = tmp_path / "release-install.md"
    guide.write_text("正式版安裝說明，不含 RC 試裝警語。\n", encoding="utf-8")
    formal_assets = tmp_path / "formal-assets"

    report = release_assets.prepare_formal_assets(
        rc_tag=f"v{VERSION}-rc.1",
        version_file=_stage2_source(tmp_path),
        rc_commit=COMMIT,
        release_tag=f"v{VERSION}",
        assets_dir=assets,
        guide=guide,
        out_dir=formal_assets,
    )

    assert report["kind"] == "release"
    share_script = f"serialwrap-share-{VERSION}.ps1"
    assert {path.name for path in formal_assets.iterdir()} == {*bundle_names, share_script, "RELEASE-INSTALL.md", "SHA256SUMS"}
    assert not (formal_assets / "RC-INSTALL.md").exists()
    assert (formal_assets / "RELEASE-INSTALL.md").read_text(encoding="utf-8").startswith("正式版安裝說明")
    assert {name: (formal_assets / name).read_bytes() for name in bundle_names} == bundle_bytes
    assert release_assets.validate_assets(
        tag=f"v{VERSION}", version_file=_stage2_source(tmp_path), tag_commit=COMMIT, assets_dir=formal_assets
    )["kind"] == "release"


def _rewrite_sums(assets: Path) -> None:
    names = sorted(path.name for path in assets.iterdir() if path.name != "SHA256SUMS")
    (assets / "SHA256SUMS").write_text(
        "".join(f"{release_assets.sha256_file(assets / name)}  {name}\n" for name in names), encoding="ascii", newline="\n"
    )


def _formal(tmp_path: Path, rc_assets: Path) -> Path:
    guide = tmp_path / "release-install.md"
    guide.write_text("正式版安裝說明\n", encoding="utf-8")
    out = tmp_path / "formal-assets"
    release_assets.prepare_formal_assets(
        rc_tag=f"v{VERSION}-rc.1", version_file=_stage2_source(tmp_path), rc_commit=COMMIT,
        release_tag=f"v{VERSION}", assets_dir=rc_assets, guide=guide, out_dir=out,
    )
    return out


@pytest.mark.memory_only
@pytest.mark.parametrize("platform", ["linux", "windows"])
def test_fixture_bundles_carry_the_manifest_the_builder_writes(tmp_path: Path, platform: str) -> None:
    """假安裝包的 manifest 必須是正式建包會寫出、schema 接受的內容；多出欄位會掩蓋發布時才出現的失敗（issue 414）。"""
    jsonschema = pytest.importorskip("jsonschema")
    bundle = _bundle(tmp_path, platform)
    manifest = json.loads((bundle / "versions" / VERSION / "release-manifest.json").read_text(encoding="utf-8"))
    schema = json.loads((ROOT / "contracts" / "release_manifest.schema.json").read_text(encoding="utf-8"))
    validator = jsonschema.validators.validator_for(schema)(schema)
    assert [error.message for error in validator.iter_errors(manifest)] == []
    assert ("provider" in manifest["components"]["share"]) == (platform == "windows")


@pytest.mark.memory_only
def test_share_script_is_bound_to_the_bundle_and_the_tag_it_is_published_with(tmp_path: Path) -> None:
    """issue 414 Z16：腳本釘住同一次發布的安裝包；換 tag、換安裝包或改動腳本都要重新產生。"""
    name, zip_name = f"serialwrap-share-{VERSION}.ps1", f"serialwrap-{VERSION}-windows-x86_64.zip"
    rc = _assets(tmp_path)
    formal = _formal(tmp_path, rc)
    for assets, tag in ((rc, f"v{VERSION}-rc.1"), (formal, f"v{VERSION}")):
        text = (assets / name).read_text(encoding="utf-8-sig")
        assert f"/releases/download/{tag}/{zip_name}" in text
        assert release_assets.sha256_file(assets / zip_name) in text
        assert f"{release_assets.sha256_file(assets / name)}  {name}" in (assets / "SHA256SUMS").read_text(encoding="ascii")
    good = (formal / name).read_bytes()
    for wrong in ((rc / name).read_bytes(), good + b"\n# x\n"):
        (formal / name).write_bytes(wrong)
        _rewrite_sums(formal)
        with pytest.raises(release_assets.ReleaseValidationError, match="分享"):
            release_assets.validate_assets(
                tag=f"v{VERSION}", version_file=_stage2_source(tmp_path), tag_commit=COMMIT, assets_dir=formal
            )


@pytest.mark.memory_only
@pytest.mark.parametrize("platform", ["linux", "windows"])
@pytest.mark.parametrize("how", ["missing", "mismatch"])
def test_bundle_without_its_share_program_is_not_publishable(tmp_path: Path, platform: str, how: str) -> None:
    bundles = {name: _bundle(tmp_path / "input", name) for name in ("linux", "windows")}
    manifest_path = bundles[platform] / "versions" / VERSION / "release-manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if how == "missing":
        del manifest["components"]["share"]
    else:
        manifest["components"]["share"]["helper"]["sha256"] = "0" * 64
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    guide = tmp_path / "guide.md"
    guide.write_text("試裝說明\n", encoding="utf-8")
    with pytest.raises(release_assets.ReleaseValidationError, match="share"):
        release_assets.prepare_rc_assets(
            tag=f"v{VERSION}-rc.1", version_file=_stage2_source(tmp_path), tag_commit=COMMIT,
            linux_bundle=bundles["linux"], windows_bundle=bundles["windows"],
            linux_symbols=_symbols_dir(bundles["linux"]), windows_symbols=_symbols_dir(bundles["windows"]),
            guide=guide, out_dir=tmp_path / "assets",
        )
    assert not (tmp_path / "assets").exists()


@pytest.mark.process_rpc
def test_release_page_carries_the_copyable_share_command(tmp_path: Path) -> None:
    """一行命令含腳本的實際摘要，只能在資產備妥後產生；RC 與正式版都附在 Release 頁面。"""
    assets = _assets(tmp_path)
    name = f"serialwrap-share-{VERSION}.ps1"
    result = subprocess.run(
        [sys.executable, str(ROOT / "scripts/rust/release_assets.py"), "share-notes", "--tag", f"v{VERSION}-rc.1",
         "--assets-dir", str(assets)], capture_output=True, timeout=60, check=False,
    )
    text = result.stdout.decode("utf-8")
    assert result.returncode == 0, result.stderr
    assert f"/releases/download/v{VERSION}-rc.1/{name}" in text and release_assets.sha256_file(assets / name) in text
    with (ROOT / ".github/workflows/release.yml").open(encoding="utf-8") as handle:
        steps = yaml.safe_load(handle)["jobs"]["promote-rc-assets"]["steps"]
    promote = next(step["run"] for step in steps if step["name"].startswith("Create formal draft"))
    publish = (ROOT / "scripts" / "rust" / "publish_rc_assets.sh").read_text(encoding="utf-8")
    for run, notes, asset in (
        (promote, '>> "$RUNNER_TEMP/release-notes.md"', '"$formal_assets/serialwrap-share-${VERSION}.ps1"'),
        (publish, '>> "$NOTES"', '"$OUT/serialwrap-share-${VERSION}.ps1"'),
    ):
        assert run.index("share-notes") < run.index("gh release create") and notes in run
        assert asset in run


@pytest.mark.process_rpc
def test_rc_publish_tool_requires_explicit_owner_confirmation() -> None:
    tool = ROOT / "scripts" / "rust" / "publish_rc_assets.sh"
    result = subprocess.run(
        ["bash", str(tool), "--tag", f"v{VERSION}-rc.1"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=10,
        check=False,
    )
    assert result.returncode == 2
    assert "--owner-confirmed" in result.stderr


@pytest.mark.memory_only
def test_rc_selector_returns_same_version_prereleases_newest_first() -> None:
    releases = [
        {"tagName": f"v{VERSION}-rc.2", "isPrerelease": True, "isDraft": False},
        {"tagName": f"v{VERSION}-rc.12", "isPrerelease": True, "isDraft": False},
        {"tagName": f"v{VERSION}-rc.3", "isPrerelease": False, "isDraft": False},
        {"tagName": "v0.4.1-rc.99", "isPrerelease": True, "isDraft": False},
        {"tagName": f"v{VERSION}-rc.20", "isPrerelease": True, "isDraft": True},
    ]
    assert release_assets.rc_candidates(releases, VERSION) == [f"v{VERSION}-rc.12", f"v{VERSION}-rc.2"]


@pytest.mark.memory_only
def test_workflow_separates_rc_validation_and_formal_promotion_from_build_jobs() -> None:
    with (ROOT / ".github/workflows/release.yml").open(encoding="utf-8") as handle:
        workflow = yaml.safe_load(handle)
    jobs = workflow["jobs"]
    rc_job = jobs["validate-rc-assets"]
    rc_run = "\n".join(step.get("run", "") for step in rc_job["steps"])
    assert "release_assets.py" in rc_run and "validate-assets" in rc_run
    assert "cargo build" not in rc_run and "mkbundle" not in rc_run and "gh release upload" not in rc_run
    promote = jobs["promote-rc-assets"]
    promote_steps = promote["steps"]
    create_run = next(step["run"] for step in promote_steps if step["name"].startswith("Create formal draft"))
    verify_rc_run = next(step["run"] for step in promote_steps if step.get("id") == "verify-rc")
    verify_run = next(step["run"] for step in promote_steps if step.get("id") == "verify-promoted")
    publish_run = next(step["run"] for step in promote_steps if step["name"] == "Publish validated formal release")
    assert "gh release create" in create_run and "--draft" in create_run
    assert "gh release upload" in create_run and "--clobber" not in create_run
    assert "gh release download" in verify_run and "validate-assets" in verify_run
    assert "release_promote_guard.py" in verify_rc_run
    assert "refs/tags/${TAG_NAME}^{commit}" in verify_rc_run
    assert "release_promote_guard.py" in verify_rc_run and '--rc-commit "$rc_commit"' in verify_rc_run
    assert "RC_COMMIT" in create_run
    assert "prepare-formal-assets" in create_run and "RELEASE-INSTALL.md" in create_run
    assert "RC-INSTALL.md" not in create_run
    assert "gh release edit" not in verify_run
    assert "gh release edit \"$TAG_NAME\" --draft=false" in publish_run
    assert "cargo build" not in create_run + verify_run + publish_run
    assert "mkbundle" not in create_run + verify_run + publish_run
    assert "--prerelease" not in create_run + verify_run + publish_run
    assert promote_steps.index(next(step for step in promote_steps if step["name"].startswith("Create formal draft"))) < promote_steps.index(next(step for step in promote_steps if step.get("id") == "verify-promoted")) < promote_steps.index(next(step for step in promote_steps if step["name"] == "Publish validated formal release"))


@pytest.mark.memory_only
def test_rc_publish_tool_binds_linux_bundle_to_gate_candidate_evidence() -> None:
    tool = (ROOT / "scripts" / "rust" / "publish_rc_assets.sh").read_text(encoding="utf-8")
    assert "--shared-evidence" in tool
    assert "gate_shared_evidence.py\" check-candidate-bundle" in tool
    assert "--candidate-bundle \"$LINUX_BUNDLE\"" in tool
    assert "--p7-run" in tool
    assert "p7_gate_report.verify_report" in tool
    assert "_windows_ev01_row_status" in tool
    assert "windows-ev01/bundle" in tool
    assert "指定 Windows bundle 與 P7 ev-01 gate 實際驗證的 bundle bytes 不同" in tool
    assert "結論：PASS（含 BLOCKED-OWNER）" in tool
    assert "release_gate_evidence.py" in tool
    for argument in ("--slice21-run", "--slice22-report", "--slice24-run", "--head \"$TAG_COMMIT\""):
        assert argument in tool


@pytest.mark.memory_only
def test_rc_tag_does_not_enter_any_build_or_fallback_job() -> None:
    with (ROOT / ".github/workflows/release.yml").open(encoding="utf-8") as handle:
        jobs = yaml.safe_load(handle)["jobs"]
    for name in (
        "project-policy", "find-rc-assets", "publish-pytest-shard", "publish-pytest", "publish-pytest-re2-shard", "publish-pytest-re2",
        "publish", "publish-windows-exe", "publish-linux-bundle",
    ):
        condition = str(jobs[name].get("if", ""))
        assert "github.event_name == 'push'" in condition
        if name != "project-policy":
            assert "needs.classify-tag.outputs.kind == 'release'" in condition
    windows_bundle = str(jobs["publish-windows-bundle"].get("if", ""))
    assert "needs.classify-tag.outputs.kind == 'release'" in windows_bundle
    assert "workflow_dispatch" in windows_bundle


@pytest.mark.memory_only
def test_every_release_bundle_build_explicitly_selects_stage2() -> None:
    with (ROOT / ".github/workflows/release.yml").open(encoding="utf-8") as handle:
        jobs = yaml.safe_load(handle)["jobs"]
    linux = "\n".join(step.get("run", "") for step in jobs["publish-linux-bundle"]["steps"])
    windows = "\n".join(step.get("run", "") for step in jobs["publish-windows-bundle"]["steps"])
    # Linux 的 stage 由退役 metadata 選出（未退役＝2，見 test_retired_release_packaging.py），不得省略。
    classify = "\n".join(step.get("run", "") for step in jobs["classify-tag"]["steps"])
    assert "release_assets.py bundle-stage --source-root ." in classify
    assert 'mkbundle.sh --release-bundle --stage "$BUNDLE_STAGE"' in linux
    # Windows 建包命令由 backfill-run 選出並執行（含 -Stage，見 test_g5_backfill_argv_*）；workflow 必須實際呼叫它。
    assert "backfill-run --kind build" in windows


def _git(repo: Path, *args: str) -> str:
    return subprocess.run(
        ["git", *args], cwd=repo, check=True, capture_output=True, text=True
    ).stdout.strip()


def _commit(repo: Path, message: str) -> str:
    subprocess.run(["git", "add", "-A"], cwd=repo, check=True, capture_output=True)
    subprocess.run(
        ["git", "-c", "user.name=測試", "-c", "user.email=test@example.invalid", "commit", "-m", message],
        cwd=repo, check=True, capture_output=True,
    )
    return _git(repo, "rev-parse", "HEAD")


def _promote_guard(repo: Path, rc_commit: str, release_commit: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            sys.executable, str(ROOT / "scripts/rust/release_promote_guard.py"),
            "--repo", str(repo), "--rc-commit", rc_commit, "--release-commit", release_commit,
        ],
        cwd=ROOT, capture_output=True, text=True, timeout=15,
    )


@pytest.mark.process_rpc
def test_promote_guard_requires_rc_ancestor_and_allows_only_status_or_document_changes(tmp_path: Path) -> None:
    newline = chr(10)

    def behavior_contract(status: str, title: str = "example") -> str:
        return newline.join([
            "schema_version: 1", "revision: 1", "changes:",
            '  - id: "BC-01"', f'    title: "{title}"', f'    status: "{status}"', "",
        ])

    repo = tmp_path / "repo"
    (repo / "contracts").mkdir(parents=True)
    (repo / "crates/sw-core").mkdir(parents=True)
    (repo / "docs").mkdir()
    (repo / "contracts/behavior_changes.yaml").write_text(behavior_contract("APPROVED"), encoding="utf-8")
    (repo / "crates/sw-core/runtime.rs").write_text("// RC bytes" + newline, encoding="utf-8")
    (repo / "docs/exit-report.md").write_text("RC gate report" + newline, encoding="utf-8")
    subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
    rc_commit = _commit(repo, "建立 RC 基線")

    (repo / "contracts/behavior_changes.yaml").write_text(behavior_contract("IMPLEMENTED"), encoding="utf-8")
    (repo / "docs/exit-report.md").write_text("更新出口報告" + newline, encoding="utf-8")
    release_commit = _commit(repo, "只更新允許的狀態與文件")
    allowed = _promote_guard(repo, rc_commit, release_commit)
    assert allowed.returncode == 0, allowed.stdout + allowed.stderr

    (repo / "contracts/behavior_changes.yaml").write_text(
        behavior_contract("IMPLEMENTED", "changed executable contract"), encoding="utf-8"
    )
    metadata_commit = _commit(repo, "變更非 status 欄位")
    metadata = _promote_guard(repo, rc_commit, metadata_commit)
    assert metadata.returncode != 0

    (repo / "crates/sw-core/runtime.rs").write_text("// changed executable bytes" + newline, encoding="utf-8")
    executable_commit = _commit(repo, "改動執行檔來源")
    executable = _promote_guard(repo, rc_commit, executable_commit)
    assert executable.returncode != 0
    assert "crates/sw-core/runtime.rs" in executable.stdout + executable.stderr

    subprocess.run(["git", "checkout", "--orphan", "unrelated"], cwd=repo, check=True, capture_output=True)
    subprocess.run(["git", "rm", "-rf", "."], cwd=repo, check=True, capture_output=True)
    (repo / "docs").mkdir(exist_ok=True)
    (repo / "docs/unrelated.md").write_text("另一條歷史" + newline, encoding="utf-8")
    unrelated_commit = _commit(repo, "建立無關歷史")
    unrelated = _promote_guard(repo, rc_commit, unrelated_commit)
    assert unrelated.returncode != 0


def _find_rc_run_step() -> str:
    workflow = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"))
    return next(step["run"] for step in workflow["jobs"]["find-rc-assets"]["steps"] if step.get("id") == "search")


@pytest.mark.process_rpc
def test_latest_invalid_same_version_rc_fails_without_falling_back(tmp_path: Path) -> None:
    newline = chr(10)
    newest = _assets(tmp_path / "newest")
    older = _assets(tmp_path / "older")
    invalid_bundle = newest / f"serialwrap-{VERSION}-windows-x86_64.zip"
    invalid_bundle.write_bytes(invalid_bundle.read_bytes() + b"invalid newer RC")
    asset_root = tmp_path / "assets"
    asset_root.mkdir()
    shutil.copytree(newest, asset_root / f"v{VERSION}-rc.2")
    shutil.copytree(older, asset_root / f"v{VERSION}-rc.1")

    fakebin = tmp_path / "fakebin"
    fakebin.mkdir()
    gh_log = tmp_path / "gh.log"
    fake_gh = fakebin / "gh"
    fake_gh.write_text(newline.join([
        f"#!{sys.executable}",
        "import json, os, shutil, sys",
        "from pathlib import Path",
        "args = sys.argv[1:]",
        "with open(os.environ['GH_LOG'], 'a', encoding='utf-8') as log: log.write(' '.join(args) + chr(10))",
        "if args[:2] == ['release', 'list']:",
        "    print(json.dumps([{'tagName': 'v" + VERSION + "-rc.2', 'isPrerelease': True, 'isDraft': False}, {'tagName': 'v" + VERSION + "-rc.1', 'isPrerelease': True, 'isDraft': False}]))",
        "elif args[:2] == ['release', 'view']:",
        "    print('true')",
        "elif args[:2] == ['release', 'download']:",
        "    destination = Path(args[args.index('--dir') + 1]); destination.mkdir(parents=True, exist_ok=True)",
        "    shutil.copytree(Path(os.environ['ASSET_ROOT']) / args[2], destination, dirs_exist_ok=True)",
        "else:",
        "    raise SystemExit(9)",
        "",
    ]), encoding="utf-8")
    fake_gh.chmod(0o755)
    fake_git = fakebin / "git"
    fake_git.write_text("#!/bin/sh" + newline + "echo " + COMMIT + newline, encoding="utf-8")
    fake_git.chmod(0o755)

    runner_temp = tmp_path / "runner-temp"
    runner_temp.mkdir()
    output = tmp_path / "github-output"
    result = subprocess.run(
        ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", _find_rc_run_step()],
        cwd=ROOT,
        env={
            **os.environ,
            "PATH": f"{fakebin}:{os.environ['PATH']}",
            "GH_TOKEN": "test-token",
            "GH_LOG": str(gh_log),
            "ASSET_ROOT": str(asset_root),
            "RUNNER_TEMP": str(runner_temp),
            "GITHUB_OUTPUT": str(output),
            "TAG_NAME": f"v{VERSION}",
        },
        capture_output=True, text=True, timeout=30,
    )
    assert result.returncode != 0, result.stdout + result.stderr
    calls = gh_log.read_text(encoding="utf-8").splitlines()
    assert any(f"release download v{VERSION}-rc.2" in call for call in calls)
    assert not any(f"release download v{VERSION}-rc.1" in call for call in calls), calls
    assert not output.exists() or "has_rc=true" not in output.read_text(encoding="utf-8")


def _write_json(path: Path, value: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, sort_keys=True) + chr(10), encoding="utf-8")


@pytest.mark.process_rpc
def test_rc_gate_evidence_requires_21_22_23_24_ready_for_the_same_head(tmp_path: Path) -> None:
    newline = chr(10)
    head = COMMIT
    s21_run = tmp_path / "s21"
    s22_report = tmp_path / "s22-gate.json"
    s24_run = tmp_path / "s24"
    s24_artifacts = s24_run / "artifacts/linux"
    s24_logs = s24_run / "logs"
    s24_artifacts.mkdir(parents=True)
    s24_logs.mkdir()
    _write_json(s21_run / "report.json", {
        "git_revision": head, "dry_run": False, "verdict": "READY_FOR_OWNER_EVIDENCE",
        "identity_problems": {"missing": [], "mismatch": []},
    })
    _write_json(s22_report, {
        "result": "PASS", "dry_run": False, "identity": {"git_revision": head},
        "identity_problems": {"missing": [], "mismatch": []},
    })
    _write_json(s24_run / "slice24.json", {
        "run_dir": str(s24_run), "missing": {}, "failed": [], "ab_mismatch": [],
        "identity_errors": [], "incomplete_runs": {}, "blocked_owner": {"case:longrun": "OD-94"},
    })
    (s24_run / "slice24.md").write_text(newline.join([
        "## 判定彙總", "", "- missing IDs：0", "- failed IDs：0", "- BLOCKED-OWNER：1",
        "- A/B mismatch：0", "- identity errors：0", "- incomplete runs：0", "",
    ]), encoding="utf-8")
    _write_json(s24_artifacts / "candidate-bundle.json", {
        "schema_version": "slice24-candidate-bundle.v1", "platform": "linux",
        "bundle_tree_sha256": "b" * 64, "files": [["release-manifest.json", "c" * 64]],
    })
    (s24_run / "driver.tsv").write_text(newline.join([
        "linux-candidate-source" + chr(9) + "0", "contract-coverage" + chr(9) + "0", "",
    ]), encoding="utf-8")
    (s24_logs / "linux-candidate-source.log").write_text(f"候選 bundle git_revision={head}" + newline, encoding="utf-8")

    command = [
        sys.executable, str(ROOT / "scripts/rust/release_gate_evidence.py"), "check",
        "--repo", str(ROOT), "--head", head, "--slice21-run", str(s21_run),
        "--slice22-report", str(s22_report), "--slice24-run", str(s24_run),
    ]

    def check() -> subprocess.CompletedProcess[str]:
        return subprocess.run(command, cwd=ROOT, capture_output=True, text=True, timeout=15)

    valid = check()
    assert valid.returncode == 0, valid.stdout + valid.stderr

    _write_json(s21_run / "report.json", {
        "git_revision": head, "dry_run": True, "verdict": "READY_FOR_OWNER_EVIDENCE",
        "identity_problems": {"missing": [], "mismatch": []},
    })
    assert check().returncode != 0
    _write_json(s21_run / "report.json", {
        "git_revision": head, "dry_run": False, "verdict": "INCOMPLETE",
        "identity_problems": {"missing": [], "mismatch": []},
    })
    assert check().returncode != 0
    _write_json(s21_run / "report.json", {"git_revision": "d" * 40, "dry_run": False, "verdict": "READY_FOR_OWNER_EVIDENCE"})
    assert check().returncode != 0
    _write_json(s21_run / "report.json", {
        "git_revision": head, "dry_run": False, "verdict": "READY_FOR_OWNER_EVIDENCE",
        "identity_problems": {"missing": [], "mismatch": []},
    })
    _write_json(s22_report, {
        "result": "PASS", "dry_run": False, "identity": {"git_revision": "d" * 40},
        "identity_problems": {"missing": [], "mismatch": []},
    })
    assert check().returncode != 0
    _write_json(s22_report, {
        "result": "PASS", "dry_run": True, "identity": {"git_revision": head},
        "identity_problems": {"missing": [], "mismatch": []},
    })
    assert check().returncode != 0
    _write_json(s22_report, {
        "result": "PASS", "dry_run": False, "identity": {"git_revision": head},
        "identity_problems": {"missing": [], "mismatch": []},
    })
    (s24_run / "driver.tsv").write_text(newline.join([
        "linux-candidate-source" + chr(9) + "0", "contract-coverage" + chr(9) + "1", "",
    ]), encoding="utf-8")
    assert check().returncode != 0
    (s24_run / "driver.tsv").write_text(newline.join([
        "linux-candidate-source" + chr(9) + "0", "contract-coverage" + chr(9) + "0", "",
    ]), encoding="utf-8")
    _write_json(s24_run / "slice24.json", {
        "run_dir": str(s24_run), "missing": {}, "failed": [], "ab_mismatch": [],
        "identity_errors": ["identity mismatch"], "incomplete_runs": {}, "blocked_owner": {},
    })
    assert check().returncode != 0
    _write_json(s24_run / "slice24.json", {
        "run_dir": str(s24_run), "missing": {}, "failed": [], "ab_mismatch": [],
        "identity_errors": [], "incomplete_runs": {}, "blocked_owner": {},
    })
    (s24_logs / "linux-candidate-source.log").write_text("候選 bundle git_revision=" + "d" * 40 + newline, encoding="utf-8")
    assert check().returncode != 0


# ---------------------------------------------------------------- v053 E3 P4／P7：Linux 同時發布 xz


LINUX_GZ = f"serialwrap-{VERSION}-linux-x86_64.tar.gz"
LINUX_XZ = f"serialwrap-{VERSION}-linux-x86_64.tar.xz"


def _members(archive: Path) -> list[tuple[str, str, int, str, str]]:
    """（路徑, 型別, 權限, link 目標, 內容 sha256）；順序即 archive 內順序。"""
    rows = []
    with tarfile.open(archive, mode="r:*") as tar:
        for member in tar.getmembers():
            kind = "file" if member.isfile() else "dir" if member.isdir() else "link" if member.issym() else "other"
            data = tar.extractfile(member).read() if member.isfile() else b""
            rows.append((member.name, kind, member.mode, member.linkname, hashlib.sha256(data).hexdigest()))
    return rows


def _rewrite_sums(assets: Path) -> None:
    rows = []
    for line in (assets / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        name = line.split("  ", 1)[1]
        if (assets / name).exists():
            rows.append(f"{release_assets.sha256_file(assets / name)}  {name}\n")
    (assets / "SHA256SUMS").write_text("".join(rows), encoding="ascii")


@pytest.mark.memory_only
def test_v053_rc_assets_publish_linux_xz_with_identical_members(tmp_path: Path) -> None:
    """P4：RC 資產同時有 tar.gz 與 tar.xz，兩者逐檔相同，且都列在 SHA256SUMS。"""
    assets = _assets(tmp_path)
    sums = (assets / "SHA256SUMS").read_text(encoding="utf-8")
    for name in (LINUX_GZ, LINUX_XZ):
        assert f"{release_assets.sha256_file(assets / name)}  {name}\n" in sums
    assert _members(assets / LINUX_GZ) == _members(assets / LINUX_XZ)
    with tarfile.open(assets / LINUX_XZ, mode="r:xz") as tar:
        assert f"serialwrap-{VERSION}-linux-x86_64/versions/{VERSION}/release-manifest.json" in tar.getnames()


@pytest.mark.memory_only
def test_v053_validate_rejects_xz_whose_content_differs_from_gzip(tmp_path: Path) -> None:
    """P4：xz 的內容與 gzip 不同（即使 SHA256SUMS 與之相符）即拒收。"""
    assets = _assets(tmp_path)
    raw = io.BytesIO()
    with tarfile.open(assets / LINUX_GZ, mode="r:gz") as source, tarfile.open(fileobj=raw, mode="w") as target:
        for member in source.getmembers():
            if member.name.endswith("/release-manifest.json"):
                data = source.extractfile(member).read() + b"\n"
                member.size = len(data)
                target.addfile(member, io.BytesIO(data))
            else:
                target.addfile(member, source.extractfile(member) if member.isfile() else None)
    (assets / LINUX_XZ).write_bytes(lzma.compress(raw.getvalue()))
    _rewrite_sums(assets)
    with pytest.raises(release_assets.ReleaseValidationError, match=r"tar\.xz 與 \S+\.tar\.gz 的內容不同"):
        release_assets.validate_assets(
            tag=f"v{VERSION}-rc.1", version_file=_stage2_source(tmp_path), tag_commit=COMMIT, assets_dir=assets
        )


@pytest.mark.memory_only
def test_v053_validate_rejects_missing_linux_xz(tmp_path: Path) -> None:
    """P4：0.5.3 起的 tag／RC／正式版白名單必須含 tar.xz；缺了即拒收（不論 SHA256SUMS 是否同步刪列）。"""
    assets = _assets(tmp_path)
    (assets / LINUX_XZ).unlink()
    _rewrite_sums(assets)
    with pytest.raises(release_assets.ReleaseValidationError, match="tar.xz"):
        release_assets.validate_assets(
            tag=f"v{VERSION}-rc.1", version_file=_stage2_source(tmp_path), tag_commit=COMMIT, assets_dir=assets
        )


@pytest.mark.memory_only
def test_v053_linux_packaging_is_reproducible(tmp_path: Path) -> None:
    """P7：同一個 bundle 目錄打包兩次（中間改動檔案時間），tar.gz 與 tar.xz 位元組都相同；擁有者正規化。"""
    bundle = _bundle(tmp_path / "input", "linux")
    first = release_assets.package_linux_bundle(bundle, tmp_path / "first")
    time.sleep(1.1)
    for path in bundle.rglob("*"):
        if not path.is_symlink():
            os.utime(path)
    second = release_assets.package_linux_bundle(bundle, tmp_path / "second")
    assert [path.name for path in first] == [LINUX_GZ, LINUX_XZ]
    assert [path.read_bytes() for path in first] == [path.read_bytes() for path in second]
    with tarfile.open(first[0], mode="r:gz") as tar:
        members = tar.getmembers()
    assert {(member.uid, member.gid, member.uname, member.gname) for member in members} == {(0, 0, "", "")}
    assert len({member.mtime for member in members}) == 1
    assert not any(member.name.endswith(".mkbundle-owner") for member in members)
    assert [member.name for member in members] == sorted(member.name for member in members)


@pytest.mark.memory_only
def test_v053_rc_publish_and_promotion_upload_linux_xz() -> None:
    """P4：RC 發布（publish_rc_assets.sh）與正式版升級（release.yml promote）都上傳 tar.xz。"""
    publish = (ROOT / "scripts" / "rust" / "publish_rc_assets.sh").read_text(encoding="utf-8")
    assert '"$OUT/serialwrap-${VERSION}-linux-x86_64.tar.xz"' in publish
    workflow = yaml.safe_load((ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8"))
    promote = "\n".join(step.get("run", "") for step in workflow["jobs"]["promote-rc-assets"]["steps"])
    assert '"$formal_assets/serialwrap-${VERSION}-linux-x86_64.tar.xz"' in promote


# ---------------------------------------------------------------- G3：0.5.3 起無可驗證 RC 時不得走舊流程


def _parse_github_output(path: Path) -> dict[str, str]:
    if not path.is_file():
        return {}
    out: dict[str, str] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        if "=" in line:
            key, value = line.split("=", 1)
            out[key] = value
    return out


def _eval_gha_if(expr: str | None, *, event_name: str, direct_needs: list[str], state: dict[str, dict]) -> bool:
    """求值 release.yml 的 job 層 if 條件（含 GitHub Actions 隱含 success() 規則）。"""
    import re as _re

    raw = (expr or "").strip()
    if raw.startswith("${{") and raw.endswith("}}"):
        raw = raw[3:-2].strip()
    status_fn = _re.compile(r"\b(?:always|cancelled|failure|success)\s*\(", _re.IGNORECASE)
    if not raw:
        return all(state[dep]["result"] == "success" for dep in direct_needs)
    if not status_fn.search(raw):
        if not all(state[dep]["result"] == "success" for dep in direct_needs):
            return False

    tokens = _re.findall(r"&&|\|\||==|!=|[()!]|'[^']*'|[A-Za-z0-9_.-]+", raw)
    pos = 0

    def peek() -> str | None:
        return tokens[pos] if pos < len(tokens) else None

    def consume(expected: str | None = None) -> str:
        nonlocal pos
        tok = tokens[pos]
        if expected is not None and tok != expected:
            raise AssertionError(f"預期 {expected!r}，得到 {tok!r}（{raw!r}）")
        pos += 1
        return tok

    def parse_or():
        left = parse_and()
        while peek() == "||":
            consume("||")
            right = parse_and()
            left = bool(left) or bool(right)
        return left

    def parse_and():
        left = parse_not()
        while peek() == "&&":
            consume("&&")
            right = parse_not()
            left = bool(left) and bool(right)
        return left

    def parse_not():
        if peek() == "!":
            consume("!")
            return not bool(parse_not())
        return parse_cmp()

    def parse_cmp():
        left = parse_atom()
        if peek() in {"==", "!="}:
            op = consume()
            right = parse_atom()
            return (left == right) if op == "==" else (left != right)
        return left

    def parse_atom():
        tok = peek()
        if tok == "(":
            consume("(")
            val = parse_or()
            consume(")")
            return val
        tok = consume()
        if tok.startswith("'") and tok.endswith("'"):
            return tok[1:-1]
        if peek() == "(":
            consume("(")
            consume(")")
            fn = tok.lower()
            if fn == "cancelled":
                return False
            if fn == "always":
                return True
            if fn == "success":
                return all(state[dep]["result"] == "success" for dep in direct_needs)
            if fn == "failure":
                return any(state[dep]["result"] == "failure" for dep in direct_needs)
            raise AssertionError(f"未支援函式：{tok}()")
        if tok == "github.event_name":
            return event_name
        if tok.startswith("needs."):
            parts = tok.split(".")
            dep = parts[1]
            if parts[2] == "result":
                return state[dep]["result"]
            if parts[2] == "outputs" and len(parts) == 4:
                return state[dep]["outputs"].get(parts[3], "")
        raise AssertionError(f"未支援識別字：{tok!r}（{raw!r}）")

    value = bool(parse_or())
    assert pos == len(tokens), f"殘留未解析符號：{tokens[pos:]}"
    return value


def _simulate_release_workflow(
    *,
    event_name: str,
    classify_outputs: dict[str, str],
    find_rc_result: str,
    find_rc_outputs: dict[str, str],
) -> dict[str, dict]:
    """展開 release.yml 全部 job 的 needs 與 if，回傳各 job 的 result 與 outputs。"""
    jobs = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"))["jobs"]
    state: dict[str, dict] = {}
    pending = dict(jobs)
    while pending:
        progressed = False
        for name, job in list(pending.items()):
            raw_needs = job.get("needs", [])
            direct = [raw_needs] if isinstance(raw_needs, str) else list(raw_needs)
            if any(dep not in state for dep in direct):
                continue
            runs = _eval_gha_if(job.get("if"), event_name=event_name, direct_needs=direct, state=state)
            if not runs:
                state[name] = {"result": "skipped", "outputs": {}}
            elif name == "classify-tag":
                state[name] = {"result": "success", "outputs": dict(classify_outputs)}
            elif name == "find-rc-assets":
                state[name] = {"result": find_rc_result, "outputs": dict(find_rc_outputs)}
            else:
                state[name] = {"result": "success", "outputs": {}}
            del pending[name]
            progressed = True
        assert progressed, f"release.yml job 依賴循環：{sorted(pending)}"
    return state


def _release_mutating_jobs() -> set[str]:
    """列出 release.yml 中任何會建立、編輯或上傳 GitHub Release 的 job。"""
    jobs = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"))["jobs"]
    mutating: set[str] = set()
    for name, job in jobs.items():
        text = "\n".join(str(step.get("run", "")) for step in job.get("steps", []))
        if any(cmd in text for cmd in ("gh release create", "gh release edit", "gh release upload")):
            mutating.add(name)
    return mutating


def _stage_repo_for_find_rc(tmp_path: Path, *, version: str, retired: bool = False) -> Path:
    """建立含 VERSION、scripts/rust 腳本與 Git 歷史的隔離 repo，供實跑 find-rc-assets 步驟。"""
    repo = tmp_path / "repo"
    (repo / "scripts" / "rust").mkdir(parents=True)
    for name in (
        "release_assets.py", "release_symbols.py", "release_promote_guard.py",
        "com0com_digest.py", "extract_com0com.py", "share_bootstrap.py",
    ):
        shutil.copyfile(ROOT / "scripts" / "rust" / name, repo / "scripts" / "rust" / name)
    (repo / "tools" / "share").mkdir(parents=True)
    shutil.copyfile(ROOT / "tools" / "share" / "bootstrap.ps1", repo / "tools" / "share" / "bootstrap.ps1")
    # 退役規則表（release_assets.bundle_plan）與它的 metadata。
    shutil.copyfile(ROOT / "tools" / "__init__.py", repo / "tools" / "__init__.py")
    shutil.copytree(ROOT / "tools" / "stage3", repo / "tools" / "stage3", ignore=shutil.ignore_patterns("__pycache__", "suites"))
    _write_retirement(repo, retired=retired)
    (repo / "VERSION").write_text(f"{version}\n", encoding="utf-8")
    (repo / "crates" / "sw-core").mkdir(parents=True)
    (repo / "crates" / "sw-core" / "runtime.rs").write_text("// initial\n", encoding="utf-8")
    (repo / "docs").mkdir()
    (repo / "docs" / "note.md").write_text("initial\n", encoding="utf-8")
    subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
    _commit(repo, "初始提交")
    return repo


def _run_find_rc_in_repo(
    tmp_path: Path,
    *,
    repo: Path,
    tag_name: str,
    releases: list[dict],
    asset_dirs: dict[str, Path],
) -> tuple[subprocess.CompletedProcess[str], dict[str, str]]:
    newline = chr(10)
    fakebin = tmp_path / "fakebin"
    fakebin.mkdir(exist_ok=True)
    releases_json = tmp_path / "fake-releases.json"
    releases_json.write_text(json.dumps(releases), encoding="utf-8")
    asset_map = tmp_path / "fake-asset-map.json"
    asset_map.write_text(json.dumps({k: str(v) for k, v in asset_dirs.items()}), encoding="utf-8")
    fake_gh = fakebin / "gh"
    fake_gh.write_text(newline.join([
        f"#!{sys.executable}",
        "import json, os, shutil, sys",
        "from pathlib import Path",
        "args = sys.argv[1:]",
        "releases = json.loads(Path(os.environ['FAKE_RELEASES']).read_text(encoding='utf-8'))",
        "asset_map = json.loads(Path(os.environ['FAKE_ASSET_MAP']).read_text(encoding='utf-8'))",
        "if args[:2] == ['release', 'list']:",
        "    print(json.dumps(releases))",
        "elif args[:2] == ['release', 'view']:",
        "    tag = args[2]",
        "    hit = next((r for r in releases if r['tagName'] == tag), None)",
        "    if hit is None: raise SystemExit(1)",
        "    print('true' if hit.get('isPrerelease') else 'false')",
        "elif args[:2] == ['release', 'download']:",
        "    tag = args[2]",
        "    if tag not in asset_map: raise SystemExit(1)",
        "    dest = Path(args[args.index('--dir') + 1]); dest.mkdir(parents=True, exist_ok=True)",
        "    shutil.copytree(Path(asset_map[tag]), dest, dirs_exist_ok=True)",
        "else:",
        "    raise SystemExit(9)",
        "",
    ]), encoding="utf-8")
    fake_gh.chmod(0o755)
    runner_temp = tmp_path / "runner-temp"
    runner_temp.mkdir(exist_ok=True)
    output = tmp_path / "github-output"
    if output.exists():
        output.unlink()
    result = subprocess.run(
        ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", _find_rc_run_step()],
        cwd=repo,
        env={
            **os.environ,
            "PATH": f"{fakebin}:{os.environ['PATH']}",
            "GH_TOKEN": "test-token",
            "FAKE_RELEASES": str(releases_json),
            "FAKE_ASSET_MAP": str(asset_map),
            "RUNNER_TEMP": str(runner_temp),
            "GITHUB_OUTPUT": str(output),
            "TAG_NAME": tag_name,
        },
        capture_output=True,
        text=True,
        timeout=30,
    )
    return result, _parse_github_output(output)


@pytest.mark.process_rpc
def test_g3_v053_formal_tag_without_rc_fails_and_blocks_all_release_jobs(tmp_path: Path) -> None:
    """G3(a)：0.5.3 起未列入 NO_RC_WAIVERS 的正式 tag（以 0.5.5 為例） 沒有 RC 時，find-rc-assets 必須失敗，不得走舊流程、不得建立或公開任何 Release。"""
    repo = _stage_repo_for_find_rc(tmp_path, version="0.5.5")
    subprocess.run(["git", "tag", "v0.5.5"], cwd=repo, check=True)

    result, outputs = _run_find_rc_in_repo(
        tmp_path, repo=repo, tag_name="v0.5.5", releases=[], asset_dirs={},
    )
    assert result.returncode != 0, f"0.5.5 無 RC 時 find-rc-assets 必須失敗：\n{result.stdout}\n{result.stderr}"
    assert outputs.get("has_rc") != "false", f"0.5.5 無 RC 時不得輸出 has_rc=false：{outputs}"

    state = _simulate_release_workflow(
        event_name="push",
        classify_outputs={"kind": "release", "version": "0.5.5", "rc_number": ""},
        find_rc_result="failure" if result.returncode != 0 else "success",
        find_rc_outputs=outputs,
    )
    mutating = _release_mutating_jobs()
    assert mutating == {"promote-rc-assets", "publish", "publish-windows-exe", "publish-linux-bundle", "publish-windows-bundle", "finalize-release"}
    executed_mutating = [name for name in sorted(mutating) if state[name]["result"] != "skipped"]
    assert executed_mutating == [], f"0.5.5 無 RC 時不得執行任何發布 job：{executed_mutating}"
    for legacy_test in ("publish-pytest-shard", "publish-pytest", "publish-pytest-re2-shard", "publish-pytest-re2"):
        assert state[legacy_test]["result"] == "skipped"


@pytest.mark.process_rpc
@pytest.mark.parametrize("mode", ["missing-asset", "draft-only-rc"])
def test_g3_v053_formal_tag_with_incomplete_rc_fails_and_blocks_release(tmp_path: Path, mode: str) -> None:
    """G3(b)：0.5.3 有同版 RC 但資產不全（或僅有草稿 RC）時，必須在建立 Release 前失敗，不得退回舊流程。"""
    repo = _stage_repo_for_find_rc(tmp_path, version="0.5.3")
    head = _git(repo, "rev-parse", "HEAD")
    subprocess.run(["git", "tag", "v0.5.3-rc.1"], cwd=repo, check=True)
    subprocess.run(["git", "tag", "v0.5.3"], cwd=repo, check=True)
    rc_assets = _assets(tmp_path / "rc-build", version="0.5.3", revision=head, tag_commit=head)
    if mode == "missing-asset":
        (rc_assets / "serialwrap-0.5.3-linux-x86_64.tar.xz").unlink()
        releases = [{"tagName": "v0.5.3-rc.1", "isPrerelease": True, "isDraft": False}]
    else:
        releases = [{"tagName": "v0.5.3-rc.1", "isPrerelease": True, "isDraft": True}]

    result, outputs = _run_find_rc_in_repo(
        tmp_path, repo=repo, tag_name="v0.5.3", releases=releases, asset_dirs={"v0.5.3-rc.1": rc_assets},
    )
    assert result.returncode != 0, f"mode={mode} 必須失敗：\n{result.stdout}\n{result.stderr}"
    state = _simulate_release_workflow(
        event_name="push",
        classify_outputs={"kind": "release", "version": "0.5.3", "rc_number": ""},
        find_rc_result="failure" if result.returncode != 0 else "success",
        find_rc_outputs=outputs,
    )
    assert [name for name in sorted(_release_mutating_jobs()) if state[name]["result"] != "skipped"] == []


@pytest.mark.process_rpc
@pytest.mark.parametrize("mode", ["rc-tag-vs-release-tag-code-diff", "rc-tag-vs-bundle-manifest-diff"])
def test_g3_v053_formal_tag_with_rc_on_other_commit_fails_before_release(tmp_path: Path, mode: str) -> None:
    """G3(c)：0.5.3 的 RC 指向另一個 commit（與正式 tag 不同提交或 bundle manifest 不符）時，必須失敗且不得發布。"""
    repo = _stage_repo_for_find_rc(tmp_path, version="0.5.3")
    rc_commit = _git(repo, "rev-parse", "HEAD")
    subprocess.run(["git", "tag", "v0.5.3-rc.1"], cwd=repo, check=True)

    if mode == "rc-tag-vs-release-tag-code-diff":
        rc_assets = _assets(tmp_path / "rc-build", version="0.5.3", revision=rc_commit, tag_commit=rc_commit)
        (repo / "crates" / "sw-core" / "runtime.rs").write_text("// changed after rc\n", encoding="utf-8")
        _commit(repo, "RC 後修改程式碼")
        subprocess.run(["git", "tag", "v0.5.3"], cwd=repo, check=True)
    else:
        other_commit = "b" * 40
        rc_assets = _assets(tmp_path / "rc-build", version="0.5.3", revision=other_commit, tag_commit=other_commit)
        subprocess.run(["git", "tag", "v0.5.3"], cwd=repo, check=True)

    releases = [{"tagName": "v0.5.3-rc.1", "isPrerelease": True, "isDraft": False}]
    result, outputs = _run_find_rc_in_repo(
        tmp_path, repo=repo, tag_name="v0.5.3", releases=releases, asset_dirs={"v0.5.3-rc.1": rc_assets},
    )
    assert result.returncode != 0, f"mode={mode} 必須失敗：\n{result.stdout}\n{result.stderr}"
    state = _simulate_release_workflow(
        event_name="push",
        classify_outputs={"kind": "release", "version": "0.5.3", "rc_number": ""},
        find_rc_result="failure" if result.returncode != 0 else "success",
        find_rc_outputs=outputs,
    )
    assert [name for name in sorted(_release_mutating_jobs()) if state[name]["result"] != "skipped"] == []


@pytest.mark.process_rpc
def test_g3_v053_valid_rc_promotion_path_still_runs_and_skips_legacy_jobs(tmp_path: Path) -> None:
    """G3 正向對照：0.5.3 有同提交（或僅文件更新）的可驗證 RC 時，promote-rc-assets 正常執行且不跑舊流程。"""
    repo = _stage_repo_for_find_rc(tmp_path, version="0.5.3")
    rc_commit = _git(repo, "rev-parse", "HEAD")
    subprocess.run(["git", "tag", "v0.5.3-rc.1"], cwd=repo, check=True)
    rc_assets = _assets(tmp_path / "rc-build", version="0.5.3", revision=rc_commit, tag_commit=rc_commit)
    (repo / "docs" / "note.md").write_text("release notes doc\n", encoding="utf-8")
    _commit(repo, "正式版前文件更新")
    subprocess.run(["git", "tag", "v0.5.3"], cwd=repo, check=True)

    releases = [{"tagName": "v0.5.3-rc.1", "isPrerelease": True, "isDraft": False}]
    result, outputs = _run_find_rc_in_repo(
        tmp_path, repo=repo, tag_name="v0.5.3", releases=releases, asset_dirs={"v0.5.3-rc.1": rc_assets},
    )
    assert result.returncode == 0, result.stdout + result.stderr
    assert outputs == {"has_rc": "true", "rc_tag": "v0.5.3-rc.1", "rc_commit": rc_commit}

    state = _simulate_release_workflow(
        event_name="push",
        classify_outputs={"kind": "release", "version": "0.5.3", "rc_number": ""},
        find_rc_result="success",
        find_rc_outputs=outputs,
    )
    assert state["promote-rc-assets"]["result"] == "success"
    for legacy in ("publish-pytest-shard", "publish-pytest", "publish-pytest-re2-shard", "publish-pytest-re2", "publish",
                   "publish-windows-exe", "publish-linux-bundle", "publish-windows-bundle", "finalize-release"):
        assert state[legacy]["result"] == "skipped"


@pytest.mark.process_rpc
def test_g3_v052_without_rc_preserves_legacy_fallback_and_publish_guard_blocks_v053(tmp_path: Path) -> None:
    """G3(d)：0.5.2 以前的舊 tag 無 RC 時行為不變（回 has_rc=false 走舊流程）；publish 本身也拒絕未列例外的版本。"""
    repo = _stage_repo_for_find_rc(tmp_path, version="0.5.2")
    subprocess.run(["git", "tag", "v0.5.2"], cwd=repo, check=True)

    result, outputs = _run_find_rc_in_repo(
        tmp_path, repo=repo, tag_name="v0.5.2", releases=[], asset_dirs={},
    )
    assert result.returncode == 0, result.stdout + result.stderr
    assert outputs == {"has_rc": "false", "rc_tag": "", "rc_commit": ""}

    state = _simulate_release_workflow(
        event_name="push",
        classify_outputs={"kind": "release", "version": "0.5.2", "rc_number": ""},
        find_rc_result="success",
        find_rc_outputs=outputs,
    )
    assert state["promote-rc-assets"]["result"] == "skipped"
    for legacy in ("publish-pytest-shard", "publish-pytest", "publish-pytest-re2-shard", "publish-pytest-re2", "publish",
                   "publish-windows-exe", "publish-linux-bundle", "publish-windows-bundle", "finalize-release"):
        assert state[legacy]["result"] == "success"

    # 縱深防線：publish 的 Verify tag matches VERSION 步驟對 0.5.2 放行、對未列例外的 0.5.5 拒絕。
    workflow = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"))
    verify_step = next(
        step["run"] for step in workflow["jobs"]["publish"]["steps"] if step.get("name") == "Verify tag matches VERSION"
    )
    for version, should_pass in (("0.5.2", True), ("0.5.5", False)):
        sub = _stage_repo_for_find_rc(tmp_path / f"pub-{version}", version=version)
        res = subprocess.run(
            ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", verify_step],
            cwd=sub,
            env={**os.environ, "TAG_NAME": f"v{version}"},
            capture_output=True,
            text=True,
            timeout=15,
        )
        if should_pass:
            assert res.returncode == 0, res.stdout + res.stderr
        else:
            assert res.returncode != 0, f"publish 不得放行 v{version}：\n{res.stdout}\n{res.stderr}"


# ---------------------------------------------------------------- 無 RC 例外與「驗證完才公開」（FR-proto-03）


@pytest.mark.memory_only
def test_no_rc_waiver_is_listed_per_version_and_void_when_any_rc_exists(tmp_path: Path) -> None:
    """例外只對明列的版本有效；同版 RC 不論出現在 release list 或 git tag，例外都失效。"""
    assert set(release_assets.NO_RC_WAIVERS) == {"0.5.3", "0.5.4", "1.0.0"}
    version_file = tmp_path / "VERSION"
    version_file.write_text("0.5.3\n", encoding="utf-8")
    assert release_assets.check_legacy_fallback("v0.5.3", version_file, [{"tagName": "v0.5.2"}], ["v0.5.30-rc.1"]).version == "0.5.3"
    for releases, tags in (([{"tagName": "v0.5.3-rc.1", "isDraft": True}], []), ([], ["v0.5.3-rc.2"])):
        with pytest.raises(release_assets.ReleaseValidationError, match="已有同版 RC"):
            release_assets.check_legacy_fallback("v0.5.3", version_file, releases, tags)
    for version in ("0.5.5", "0.6.0", "1.0.1"):
        version_file.write_text(f"{version}\n", encoding="utf-8")
        with pytest.raises(release_assets.ReleaseValidationError, match="禁止退回舊流程"):
            release_assets.check_legacy_fallback(f"v{version}", version_file)


@pytest.mark.process_rpc
@pytest.mark.parametrize("rc_tag", [False, True])
def test_no_rc_waiver_find_step_runs_build_path_only_without_rc_tag(tmp_path: Path, rc_tag: bool) -> None:
    """實跑 find-rc-assets：0.5.3 沒有任何 RC 時走建置流程；只有 git tag（草稿看不到）時仍拒絕。"""
    repo = _stage_repo_for_find_rc(tmp_path, version="0.5.3")
    subprocess.run(["git", "tag", "v0.5.3"], cwd=repo, check=True)
    if rc_tag:
        subprocess.run(["git", "tag", "v0.5.3-rc.1"], cwd=repo, check=True)
    result, outputs = _run_find_rc_in_repo(tmp_path, repo=repo, tag_name="v0.5.3", releases=[], asset_dirs={})
    if rc_tag:
        assert result.returncode != 0 and "has_rc" not in outputs, result.stdout + result.stderr
    else:
        assert result.returncode == 0 and outputs["has_rc"] == "false", result.stdout + result.stderr


@pytest.mark.memory_only
def test_only_finalize_or_promote_can_publish_and_finalize_waits_for_every_build() -> None:
    """無 RC 路徑先建草稿；只有 finalize-release（等全部建置 job）與 promote-rc-assets 會公開。"""
    jobs = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"))["jobs"]
    runs = {name: "\n".join(str(s.get("run", "")) for s in job.get("steps", [])) for name, job in jobs.items()}
    assert {name for name, text in runs.items() if "--draft=false" in text} == {"finalize-release", "promote-rc-assets"}
    creates = [line for text in runs.values() for line in text.splitlines() if "gh release create" in line]
    assert len(creates) == 2 and all(" --draft " in line for line in creates), creates
    job = jobs["finalize-release"]
    assert set(job["needs"]) == {
        "publish", "publish-windows-exe", "publish-linux-bundle", "publish-windows-bundle", "classify-tag", "find-rc-assets",
    }
    assert job["if"] == jobs["publish"]["if"], "不得加入 always()／!cancelled()：前置 job 失敗時必須停在草稿"
    assert "continue-on-error" not in job and not any("continue-on-error" in s or "if" in s for s in job["steps"])


FAKE_DRAFT_GH = """
import fnmatch, json, os, shutil, sys
from pathlib import Path
args = sys.argv[1:]
root = Path(os.environ["FAKE_RELEASE"])
state = json.loads((root / "state.json").read_text())
assets = root / "assets"
with (root / "calls.txt").open("a") as log:
    log.write(" ".join(args[:2] + [a for a in args if a.startswith("--draft")]) + "\\n")
verb = args[1]
if verb == "list":
    print(json.dumps(state.get("list", [])))
elif verb == "view":
    if not state["exists"] or os.environ.get("FAKE_VIEW_FAILS"):
        raise SystemExit(1)
    fields = args[args.index("--json") + 1]
    draft = str(state["draft"]).lower()
    print({"isDraft": draft, "isPrerelease": "false"}.get(fields, draft + " false"))
elif verb == "create":
    state.update(exists=True, draft="--draft" in args)
elif verb == "download":
    dest = Path(args[args.index("--dir") + 1])
    patterns = [args[i + 1] for i, a in enumerate(args) if a == "--pattern"] or ["*"]
    for path in assets.iterdir():
        if any(fnmatch.fnmatch(path.name, p) for p in patterns):
            shutil.copyfile(path, dest / path.name)
elif verb == "upload":
    names = [name for name in args[3:] if not name.startswith("--")]
    if os.environ.get("FAKE_UPLOAD_LOST") in [Path(n).name for n in names]:
        (assets / os.environ["FAKE_UPLOAD_LOST"]).unlink(missing_ok=True)
        raise SystemExit(1)
    for name in names:
        shutil.copyfile(name, assets / Path(name).name)
        if os.environ.get("FAKE_CORRUPT") == Path(name).name:
            (assets / Path(name).name).write_bytes(b"corrupt")
elif verb == "edit":
    if "--notes-file" in args:
        shutil.copyfile(args[args.index("--notes-file") + 1], root / "notes.md")
    state["draft"] = "--draft=false" not in args
else:
    raise SystemExit(9)
(root / "state.json").write_text(json.dumps(state))
"""


def _run_release_steps(tmp_path: Path, job: str, step_ids: list[str], *, repo: Path, extra_env: dict[str, str]):
    """依序實跑 job 內指定步驟（前一步失敗即停），回傳最後一步的結果。"""
    steps = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"))["jobs"][job]["steps"]
    fakebin = tmp_path / "gh-bin"
    fakebin.mkdir(exist_ok=True)
    (fakebin / "gh").write_text(f"#!{sys.executable}\n{FAKE_DRAFT_GH}", encoding="utf-8")
    (fakebin / "gh").chmod(0o755)
    result = None
    for key in step_ids:
        script = next(s["run"] for s in steps if key in (s.get("id"), s.get("name")))
        result = subprocess.run(
            ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", script], cwd=repo, capture_output=True, text=True, timeout=60,
            env={**os.environ, "PATH": f"{fakebin}:{os.environ['PATH']}", "TAG_NAME": f"v{VERSION}", "VERSION": VERSION, **extra_env},
        )
        if result.returncode != 0:
            break
    return result


def _draft_release(tmp_path: Path, *, exists: bool = True, draft: bool = True, retired: bool = False) -> tuple[Path, dict[str, str], Path]:
    """建出 Linux／Windows job 上傳後的草稿：兩平台資產、不含安裝說明的 SHA256SUMS、wheel 與 PyInstaller exe（退役後沒有這三個檔）。"""
    repo = _stage_repo_for_find_rc(tmp_path, version=VERSION, retired=retired)
    guide = repo / "docs" / "rust-refactor" / "stage2-release-install.md"
    guide.parent.mkdir(parents=True)
    guide.write_text("安裝說明\n", encoding="utf-8")
    _commit(repo, "安裝說明")
    subprocess.run(["git", "tag", f"v{VERSION}"], cwd=repo, check=True)
    head = _git(repo, "rev-parse", "HEAD")
    release = tmp_path / "release"
    assets = release / "assets"
    source = _assets(tmp_path / "build", stage="3" if retired else "rust-2", revision=head, tag_commit=head)
    shutil.copytree(source, assets)
    (assets / "RC-INSTALL.md").unlink()
    share = f"serialwrap-share-{VERSION}.ps1"
    (assets / share).write_bytes(
        release_assets.share_script(assets / f"serialwrap-{VERSION}-windows-x86_64.zip", f"v{VERSION}")
    )
    names = sorted(path.name for path in assets.iterdir() if path.name != "SHA256SUMS")
    (assets / "SHA256SUMS").write_text(
        "".join(f"{release_assets.sha256_file(assets / name)}  {name}\n" for name in names), encoding="ascii"
    )
    subprocess.run(["git", "remote", "add", "origin", str(repo)], cwd=repo, check=True)
    extra = () if retired else (f"serialwrap-{VERSION}-py3-none-any.whl", "serialwrap.exe", "serialwrapd.exe")
    for name in extra:
        (assets / name).write_bytes(f"payload:{name}".encode())
    (release / "state.json").write_text(json.dumps({"exists": exists, "draft": draft}), encoding="utf-8")
    runner = tmp_path / "runner-temp"
    runner.mkdir()
    (runner / "release-notes.md").write_text("發布內容\n", encoding="utf-8")
    # 各建置 job 上傳前記下的摘要（job outputs）。
    env = {
        "FAKE_RELEASE": str(release), "RUNNER_TEMP": str(runner), "GITHUB_OUTPUT": str(tmp_path / "out"),
        "BUNDLE_SUMS": (assets / "SHA256SUMS").read_text(encoding="ascii") + "\n",
        "EXTRA_SUMS": "".join(f"{release_assets.sha256_file(assets / name)}  {name}\n" for name in extra) or "\n\n",
        "BUNDLE_STAGE": "3" if retired else "2", "GITHUB_STEP_SUMMARY": str(tmp_path / "summary.md"),
    }
    return repo, env, release


FINALIZE_STEPS = ["complete-draft", "verify-draft", "publish-validated"]


@pytest.mark.process_rpc
def test_finalize_publishes_only_after_whole_asset_set_validates(tmp_path: Path) -> None:
    repo, env, release = _draft_release(tmp_path)
    result = _run_release_steps(tmp_path, "finalize-release", FINALIZE_STEPS, repo=repo, extra_env=env)
    assert result.returncode == 0, result.stdout + result.stderr
    assert json.loads((release / "state.json").read_text())["draft"] is False
    assert "  RELEASE-INSTALL.md\n" in (release / "assets" / "SHA256SUMS").read_text(encoding="ascii")
    notes = (release / "notes.md").read_text(encoding="utf-8")
    assert notes.startswith("發布內容") and f"serialwrap-share-{VERSION}.ps1" in notes
    calls = (release / "calls.txt").read_text().splitlines()
    assert calls.index("release edit --draft=false") > max(i for i, c in enumerate(calls) if c.startswith("release download"))


@pytest.mark.process_rpc
def test_finalize_can_rerun_after_lost_upload_and_after_publication(tmp_path: Path) -> None:
    """上傳中斷（舊 SHA256SUMS 已刪、新檔未到）後可重跑；公開後重跑只核對，不改寫。"""
    repo, env, release = _draft_release(tmp_path)
    notes = Path(env["RUNNER_TEMP"]) / "release-notes.md"

    def rerun(**more: str):
        # 重跑是新的 runner：RUNNER_TEMP 為空，發布內容由前一步重新產生。
        shutil.rmtree(env["RUNNER_TEMP"])
        notes.parent.mkdir()
        notes.write_text("發布內容\n", encoding="utf-8")
        return _run_release_steps(tmp_path, "finalize-release", FINALIZE_STEPS, repo=repo, extra_env={**env, **more})

    assert rerun(FAKE_UPLOAD_LOST="SHA256SUMS").returncode != 0
    assert not (release / "assets" / "SHA256SUMS").exists() and json.loads((release / "state.json").read_text())["draft"] is True
    result = rerun()
    assert result.returncode == 0, result.stdout + result.stderr
    before = (release / "calls.txt").read_text().splitlines()
    result = rerun()
    assert result.returncode == 0, result.stdout + result.stderr
    assert not any(verb in call for call in (release / "calls.txt").read_text().splitlines()[len(before):] for verb in ("upload", "edit"))
    (release / "assets" / "RELEASE-INSTALL.md").write_text("被換掉的說明\n", encoding="utf-8")
    assert rerun().returncode != 0


@pytest.mark.process_rpc
@pytest.mark.parametrize("fault", [
    "missing-windows", "missing-exe", "tampered-exe", "extra-file", "tampered-bundle", "corrupt-upload", "already-public", "rc-appeared", "state-unknown",
])
def test_finalize_keeps_release_unpublished_on_any_fault(tmp_path: Path, fault: str) -> None:
    """任一資產缺少、多出、內容不符、已公開但不完整，或期間出現同版 RC：流程失敗，且從不執行公開。"""
    repo, env, release = _draft_release(tmp_path, draft=fault != "already-public")
    assets = release / "assets"
    if fault == "missing-windows":
        (assets / f"serialwrap-{VERSION}-windows-x86_64.zip").unlink()
    elif fault == "missing-exe":
        (assets / "serialwrapd.exe").unlink()
    elif fault == "tampered-exe":
        (assets / "serialwrap.exe").write_bytes(b"x")
    elif fault == "extra-file":
        (assets / "unexpected.bin").write_bytes(b"x")
    elif fault == "tampered-bundle":
        with (assets / f"serialwrap-{VERSION}-linux-x86_64.tar.gz").open("ab") as handle:
            handle.write(b"x")
    elif fault == "corrupt-upload":
        env["FAKE_CORRUPT"] = "RELEASE-INSTALL.md"
    elif fault == "state-unknown":
        env["FAKE_VIEW_FAILS"] = "1"
    elif fault == "rc-appeared":
        subprocess.run(["git", "tag", f"v{VERSION}-rc.1"], cwd=repo, check=True)
    result = _run_release_steps(tmp_path, "finalize-release", FINALIZE_STEPS, repo=repo, extra_env=env)
    assert result.returncode != 0, result.stdout + result.stderr
    assert "--draft=false" not in (release / "calls.txt").read_text()


# Python daemon 退役後（retired:true，BUNDLE_STAGE=3）的正式版流程：
#
# | 檢查點                               | BUNDLE_STAGE=2                 | BUNDLE_STAGE=3                                |
# |--------------------------------------|--------------------------------|-----------------------------------------------|
# | wheel／serialwrap.exe／serialwrapd.exe | 建置、上傳，finalize 必須恰有三檔 | 不建置不上傳；finalize 看到任何一個就失敗      |
# | 草稿的建立、各 job 的 needs／if        | 不變                           | 同左（job 照跑，只略過上述步驟）               |
# | 重新下載驗證通過之後                   | 公開                           | 停在草稿，job summary 寫明待擁有者核准         |
# | 擁有者手動公開後重跑                   | 只核對、不改寫                 | 同左                                          |
# | BUNDLE_STAGE 缺漏或不明                | 失敗，不公開                   | 同左                                          |


@pytest.mark.process_rpc
def test_retired_finalize_stops_at_validated_draft(tmp_path: Path) -> None:
    repo, env, release = _draft_release(tmp_path, retired=True)
    result = _run_release_steps(tmp_path, "finalize-release", FINALIZE_STEPS, repo=repo, extra_env=env)
    assert result.returncode == 0, result.stdout + result.stderr
    assert json.loads((release / "state.json").read_text())["draft"] is True
    calls = (release / "calls.txt").read_text()
    assert "--draft=false" not in calls and calls.count("release download") == 2
    assert "  RELEASE-INSTALL.md\n" in (release / "assets" / "SHA256SUMS").read_text(encoding="ascii")
    summary = Path(env["GITHUB_STEP_SUMMARY"]).read_text(encoding="utf-8")
    assert "草稿" in summary and "擁有者核准" in summary and f"v{VERSION}" in summary


@pytest.mark.process_rpc
def test_retired_finalize_rerun_after_owner_publication_only_verifies(tmp_path: Path) -> None:
    repo, env, release = _draft_release(tmp_path, retired=True)
    assert _run_release_steps(tmp_path, "finalize-release", FINALIZE_STEPS, repo=repo, extra_env=env).returncode == 0
    state = json.loads((release / "state.json").read_text())
    (release / "state.json").write_text(json.dumps({**state, "draft": False}), encoding="utf-8")
    before = len((release / "calls.txt").read_text().splitlines())
    Path(env["GITHUB_STEP_SUMMARY"]).unlink()
    shutil.rmtree(env["RUNNER_TEMP"])
    Path(env["RUNNER_TEMP"]).mkdir()
    (Path(env["RUNNER_TEMP"]) / "release-notes.md").write_text("發布內容\n", encoding="utf-8")
    result = _run_release_steps(tmp_path, "finalize-release", FINALIZE_STEPS, repo=repo, extra_env=env)
    assert result.returncode == 0, result.stdout + result.stderr
    assert not any(verb in call for call in (release / "calls.txt").read_text().splitlines()[before:] for verb in ("upload", "edit"))
    assert not Path(env["GITHUB_STEP_SUMMARY"]).exists()


@pytest.mark.process_rpc
@pytest.mark.parametrize("fault", ["leftover-wheel", "recorded-exe", "rc-appeared", "stage-2", "stage-empty", "stage-unknown"])
def test_retired_finalize_rejects_python_assets_and_unknown_stage(tmp_path: Path, fault: str) -> None:
    repo, env, release = _draft_release(tmp_path, retired=True)
    if fault in ("leftover-wheel", "recorded-exe"):
        name = f"serialwrap-{VERSION}-py3-none-any.whl" if fault == "leftover-wheel" else "serialwrap.exe"
        path = release / "assets" / name
        path.write_bytes(b"x")
        if fault == "recorded-exe":
            env["EXTRA_SUMS"] = f"{release_assets.sha256_file(path)}  {name}\n"
    elif fault == "rc-appeared":
        subprocess.run(["git", "tag", f"v{VERSION}-rc.1"], cwd=repo, check=True)
    else:
        env["BUNDLE_STAGE"] = {"stage-2": "2", "stage-empty": "", "stage-unknown": "4"}[fault]
    result = _run_release_steps(tmp_path, "finalize-release", FINALIZE_STEPS, repo=repo, extra_env=env)
    assert result.returncode != 0, result.stdout + result.stderr
    assert "--draft=false" not in (release / "calls.txt").read_text()


@pytest.mark.process_rpc
@pytest.mark.parametrize(("stage", "ok", "public"), [("2", True, True), ("3", True, False), ("", False, False), ("4", False, False)])
def test_promotion_publishes_or_stops_at_draft_by_stage(tmp_path: Path, stage: str, ok: bool, public: bool) -> None:
    """有 RC 的正式版走 promote-rc-assets：退役後同樣停在驗證過的草稿。"""
    repo, env, release = _draft_release(tmp_path, retired=stage == "3")
    env["BUNDLE_STAGE"] = stage
    result = _run_release_steps(tmp_path, "promote-rc-assets", ["Publish validated formal release"], repo=repo, extra_env=env)
    assert (result.returncode == 0) is ok, result.stdout + result.stderr
    assert json.loads((release / "state.json").read_text())["draft"] is not public
    summary = Path(env["GITHUB_STEP_SUMMARY"])
    assert (summary.is_file() and "擁有者核准" in summary.read_text(encoding="utf-8")) is (stage == "3")


@pytest.mark.memory_only
def test_python_assets_are_built_only_before_retirement() -> None:
    """退役後 wheel 與 exe 的步驟全部略過；job 本身照跑，finalize-release 才不會因前置 job 被略過而不執行。"""
    jobs = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"))["jobs"]
    stage = "needs.classify-tag.outputs.bundle_stage"
    active_only = f"${{{{ {stage} == '2' }}}}"
    decide = next(s for s in jobs["classify-tag"]["steps"] if s.get("id") == "bundle-stage")
    assert jobs["classify-tag"]["outputs"]["bundle_stage"] == "${{ steps.bundle-stage.outputs.stage }}"
    assert decide["run"] == 'python3 scripts/rust/release_assets.py bundle-stage --source-root . --github-output "$GITHUB_OUTPUT"'
    publish = {s["name"]: s.get("if") for s in jobs["publish"]["steps"]}
    wheel = {"Install build dependencies", "Build wheel", "Upload wheel to release", "Record wheel digest for finalize-release"}
    assert {name for name, cond in publish.items() if cond is not None} == wheel
    assert {publish[name] for name in wheel} == {active_only}
    assert {s.get("if") for s in jobs["publish-windows-exe"]["steps"]} == {active_only}
    for name in ("publish", "publish-windows-exe", "promote-rc-assets", "finalize-release"):
        assert "classify-tag" in jobs[name]["needs"] and "bundle_stage" not in jobs[name]["if"]
    assert jobs["finalize-release"]["env"]["BUNDLE_STAGE"] == f"${{{{ {stage} }}}}"
    promote = next(s for s in jobs["promote-rc-assets"]["steps"] if s["name"] == "Publish validated formal release")
    assert promote["env"]["BUNDLE_STAGE"] == f"${{{{ {stage} }}}}"


@pytest.mark.process_rpc
@pytest.mark.parametrize(("exists", "draft", "ok"), [(False, False, True), (True, True, True), (True, False, False)])
def test_publish_creates_or_reuses_draft_and_refuses_public_release(tmp_path: Path, exists: bool, draft: bool, ok: bool) -> None:
    repo, env, release = _draft_release(tmp_path, exists=exists, draft=draft)
    result = _run_release_steps(tmp_path, "publish", ["recheck-rc", "Create GitHub Release"], repo=repo, extra_env=env)
    assert (result.returncode == 0) is ok, result.stdout + result.stderr
    if ok:
        assert json.loads((release / "state.json").read_text()) == {"exists": True, "draft": True}


@pytest.mark.process_rpc
def test_publish_refuses_when_only_a_draft_rc_exists(tmp_path: Path) -> None:
    """草稿 RC 沒有 git tag、唯讀 token 也看不到；publish 建立 Release 前必須自己查到並拒絕。"""
    repo, env, release = _draft_release(tmp_path, exists=False)
    (release / "state.json").write_text(json.dumps(
        {"exists": False, "draft": False, "list": [{"tagName": f"v{VERSION}-rc.1", "isPrerelease": True, "isDraft": True}]}
    ), encoding="utf-8")
    result = _run_release_steps(tmp_path, "publish", ["recheck-rc", "Create GitHub Release"], repo=repo, extra_env=env)
    assert result.returncode != 0 and "已有同版 RC" in result.stdout + result.stderr
    assert "release create" not in (release / "calls.txt").read_text()


@pytest.mark.memory_only
def test_backfill_refuses_draft_and_new_steps_use_pipefail() -> None:
    """補傳不得改寫未完成的草稿；GitHub 預設 bash 沒有 pipefail，發布關卡的步驟必須明寫 shell: bash。"""
    jobs = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"))["jobs"]
    guard = next(s["run"] for s in jobs["publish-windows-bundle"]["steps"] if s.get("id") == "refuse-dispatch-overwrite")
    assert "--json isDraft" in guard and guard.index("isDraft") < guard.index("check_names=")
    # 公開後單獨重跑建置 job 時，必須在上傳前就停止（否則會覆寫已公開的 SHA256SUMS）。
    for job, first_upload in (
        ("publish-windows-exe", 'gh release upload "$env:TAG_NAME"'), ("publish-linux-bundle", 'gh release upload "$TAG_NAME"'),
        ("publish-windows-bundle", 'gh release upload "$TAG_NAME"'),
    ):
        run = next(str(s["run"]) for s in jobs[job]["steps"] if first_upload in str(s.get("run", "")))
        assert "建置 job 不得改寫附件" in run and run.index("isDraft") < run.index(first_upload), job
    steps = {s.get("id"): s for name in ("publish", "finalize-release") for s in jobs[name]["steps"]}
    assert all(steps[key]["shell"] == "bash" for key in ("recheck-rc", *FINALIZE_STEPS))


# ---------------------------------------------------------------- G1：建包獨占暫存目錄與不覆寫交付


@pytest.mark.memory_only
def test_g1_preexisting_partial_file_is_preserved_on_success_and_failure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """G1(a)：別人的 .tar.partial 已存在時，建包使用獨占暫存目錄，無論成功或失敗都不得刪除別人的 partial 檔。"""
    bundle = _bundle(tmp_path / "input", "linux")
    out_dir = tmp_path / "out"
    out_dir.mkdir()
    foreign_partial = out_dir / f".{bundle.name}.tar.partial"
    foreign_partial.write_bytes(b"other-caller-partial")

    gz_path, xz_path = release_assets.package_linux_bundle(bundle, out_dir)
    assert gz_path.is_file() and xz_path.is_file()
    assert foreign_partial.is_file(), "別人的 .tar.partial 不得被刪除"
    assert foreign_partial.read_bytes() == b"other-caller-partial"

    out_fail = tmp_path / "out-fail"
    out_fail.mkdir()
    foreign_partial_fail = out_fail / f".{bundle.name}.tar.partial"
    foreign_partial_fail.write_bytes(b"other-caller-partial-2")
    monkeypatch.setattr(
        release_assets, "compare_linux_archives", lambda *_a, **_kw: (_ for _ in ()).throw(RuntimeError("boom"))
    )
    with pytest.raises(RuntimeError, match="boom"):
        release_assets.package_linux_bundle(bundle, out_fail)
    assert foreign_partial_fail.is_file(), "失敗路徑也不得刪除別人的 .tar.partial"
    assert foreign_partial_fail.read_bytes() == b"other-caller-partial-2"
    assert sorted(p.name for p in out_fail.iterdir()) == [foreign_partial_fail.name]


@pytest.mark.memory_only
def test_g1_existing_destination_is_refused_without_overwrite_or_delete_on_race(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """G1(b)：目的檔已存在（含前置與競態出現）時必須拒絕覆寫、保留既有檔，且不殘留半成品。"""
    bundle = _bundle(tmp_path / "input", "linux")
    # 1. 前置即存在
    out_pre = tmp_path / "out-pre"
    out_pre.mkdir()
    existing_gz = out_pre / f"{bundle.name}.tar.gz"
    existing_gz.write_bytes(b"preexisting-gz")
    with pytest.raises(release_assets.ReleaseValidationError, match="已存在"):
        release_assets.package_linux_bundle(bundle, out_pre)
    assert existing_gz.read_bytes() == b"preexisting-gz"
    assert sorted(p.name for p in out_pre.iterdir()) == [existing_gz.name]

    # 2. 競態：檢查過後、交付前，另一呼叫把 xz 寫到目的路徑
    out_race = tmp_path / "out-race"
    out_race.mkdir()
    race_xz = out_race / f"{bundle.name}.tar.xz"
    real_gzip = release_assets.gzip.GzipFile

    class _RaceGzipFile(real_gzip):
        def __exit__(self, exc_type, exc, tb):
            try:
                return super().__exit__(exc_type, exc, tb)
            finally:
                if self.mode == release_assets.gzip.WRITE and not race_xz.exists():
                    race_xz.write_bytes(b"concurrent-caller-xz")

    monkeypatch.setattr(release_assets.gzip, "GzipFile", _RaceGzipFile)
    with pytest.raises(release_assets.ReleaseValidationError, match="已存在"):
        release_assets.package_linux_bundle(bundle, out_race)
    assert race_xz.is_file(), "競態下既有的目的檔絕不能被 except 分支刪掉"
    assert race_xz.read_bytes() == b"concurrent-caller-xz"
    assert sorted(p.name for p in out_race.iterdir()) == [race_xz.name]


@pytest.mark.memory_only
def test_g1_mid_packaging_failure_and_interrupt_leave_output_dir_clean(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """G1(c)：壓縮或校驗中途失敗／中斷時，目的目錄乾淨、不留下看似成品的檔案或暫存目錄。"""
    bundle = _bundle(tmp_path / "input", "linux")
    out_dir = tmp_path / "out"
    out_dir.mkdir()
    keep = out_dir / "keep.txt"
    keep.write_bytes(b"keep-me")

    # 校驗（compare_linux_archives）執行當下，最終檔名尚未落進 out_dir，且中斷後目錄完全乾淨。
    seen_final_during_compare: list[str] = []

    def _interrupt_compare(gz: Path, xz: Path) -> int:
        for name in (f"{bundle.name}.tar.gz", f"{bundle.name}.tar.xz"):
            if (out_dir / name).exists():
                seen_final_during_compare.append(name)
        raise KeyboardInterrupt("simulated-interrupt")

    monkeypatch.setattr(release_assets, "compare_linux_archives", _interrupt_compare)
    with pytest.raises(KeyboardInterrupt, match="simulated-interrupt"):
        release_assets.package_linux_bundle(bundle, out_dir)
    assert seen_final_during_compare == [], f"校驗完成前不應把成品名寫到目的目錄：{seen_final_during_compare}"
    assert sorted(p.name for p in out_dir.iterdir()) == ["keep.txt"]
    assert keep.read_bytes() == b"keep-me"


# ---------------------------------------------------------------- G1 補強（第 2 輪審查）：交付當下的衝突與不支援 hard link


def _rc_prepare_kwargs(tmp_path: Path, out: Path) -> dict:
    linux = _bundle(tmp_path / "input", "linux")
    windows = _bundle(tmp_path / "input", "windows")
    guide = tmp_path / "guide.md"
    guide.write_text("試裝說明\n", encoding="utf-8")
    return dict(
        tag=f"v{VERSION}-rc.1", version_file=_stage2_source(tmp_path), tag_commit=COMMIT,
        linux_bundle=linux, windows_bundle=windows,
        linux_symbols=_symbols_dir(linux), windows_symbols=_symbols_dir(windows),
        guide=guide, out_dir=out,
    )


@pytest.mark.memory_only
def test_g1_delivery_time_conflict_never_deletes_foreign_files_in_destination_dir(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """G1：目的目錄在交付當下被別的呼叫者占用時，只拒絕、不得遞迴刪除目的目錄內不是自己放的檔案。

    不依賴單一實作：目錄交付前後的兩個可能的關鍵動作（mkdir 與原子改名）都在落地當下植入別人的檔案。
    """
    out = tmp_path / "assets"
    kwargs = _rc_prepare_kwargs(tmp_path, out)
    foreign_name = "RC-INSTALL.md"
    foreign_bytes = b"concurrent-caller-file"

    def _plant() -> None:
        out.mkdir(exist_ok=True)
        (out / foreign_name).write_bytes(foreign_bytes)

    real_mkdir = os.mkdir

    def _mkdir_then_plant(path, *args, **kw):
        real_mkdir(path, *args, **kw)
        if Path(path) == out:
            _plant()

    monkeypatch.setattr(release_assets.os, "mkdir", _mkdir_then_plant)
    real_rename = getattr(release_assets, "_rename_noreplace", None)

    def _plant_then_rename(src, dst):
        if Path(dst) == out:
            _plant()
        return real_rename(src, dst)

    if real_rename is not None:
        monkeypatch.setattr(release_assets, "_rename_noreplace", _plant_then_rename)

    with pytest.raises(release_assets.ReleaseValidationError):
        release_assets.prepare_rc_assets(**kwargs)
    assert (out / foreign_name).read_bytes() == foreign_bytes, "別人放進目的目錄的檔案不得被刪除"
    assert sorted(p.name for p in out.iterdir()) == [foreign_name], "不得在別人占用的目錄留下自己的半成品"
    assert not [p for p in tmp_path.iterdir() if p.name.startswith(".assets.tmp.")], "暫存目錄須清除"


@pytest.mark.memory_only
def test_g1_directory_is_delivered_by_one_atomic_noreplace_rename(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """G1：目的目錄名下不得出現不完整的資產集合：交付前不存在，交付當下一次出現且已齊全。"""
    out = tmp_path / "assets"
    kwargs = _rc_prepare_kwargs(tmp_path, out)
    seen: list[list[str]] = []
    real_link, real_mkdir = os.link, os.mkdir

    def _spy_link(src, dst, *a, **kw):
        seen.append(sorted(p.name for p in out.iterdir()) if out.is_dir() else [])
        return real_link(src, dst, *a, **kw)

    monkeypatch.setattr(release_assets.os, "link", _spy_link)
    monkeypatch.setattr(release_assets.os, "mkdir", lambda p, *a, **k: (_ for _ in ()).throw(AssertionError("不得先建空的公開目錄再逐檔填入")) if Path(p) == out else real_mkdir(p, *a, **k))
    release_assets.prepare_rc_assets(**kwargs)
    assert all(names == [] for names in seen), f"逐檔交付時目的目錄已公開部分檔案：{seen}"
    assert (out / "SHA256SUMS").is_file()
    assert [p.name for p in out.parent.iterdir() if p.name.startswith(".assets.tmp.")] == [], "外層暫存目錄須清掉"


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("umask", [0o077, 0o022, 0o027])
def test_g1_delivered_directory_mode_follows_umask(tmp_path: Path, umask: int) -> None:
    """交付目錄的權限和同一位置直接 mkdir 相同：umask 077 時不得變成其他帳號可列舉。"""
    out = tmp_path / "assets"
    kwargs = _rc_prepare_kwargs(tmp_path, out)
    old = os.umask(umask)
    try:
        plain = tmp_path / "plain"
        plain.mkdir()
        release_assets.prepare_rc_assets(**kwargs)
    finally:
        os.umask(old)
    assert oct(out.stat().st_mode & 0o7777) == oct(plain.stat().st_mode & 0o7777)


@pytest.mark.memory_only
def test_g1_no_hardlink_fallback_never_exposes_partial_final_file(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """G1：檔案系統不支援 hard link 時，不得以最終檔名逐步寫入；複製期間最終檔名不存在。"""
    import errno

    bundle = _bundle(tmp_path / "input", "linux")
    out_dir = tmp_path / "out"
    out_dir.mkdir()
    finals = [out_dir / f"{bundle.name}.tar.gz", out_dir / f"{bundle.name}.tar.xz"]
    visible_during_copy: list[str] = []
    real_copy = release_assets.shutil.copyfileobj

    def _spy_copy(*a, **kw):
        visible_during_copy.extend(p.name for p in finals if p.exists())
        return real_copy(*a, **kw)

    def _no_link(*_a, **_kw):
        raise OSError(errno.ENOTSUP, "hard link 不支援")

    monkeypatch.setattr(release_assets.os, "link", _no_link)
    monkeypatch.setattr(release_assets.shutil, "copyfileobj", _spy_copy)
    release_assets.package_linux_bundle(bundle, out_dir)
    assert visible_during_copy == [], f"複製過程中最終檔名已存在（截斷風險）：{visible_during_copy}"
    assert all(p.is_file() and p.stat().st_size > 0 for p in finals)
    assert sorted(p.name for p in out_dir.iterdir()) == sorted(p.name for p in finals)


@pytest.mark.memory_only
def test_g1_no_hardlink_and_no_atomic_primitive_refuses_before_final_name_exists(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """G1：hard link 與原子不覆寫改名都不可用時，建立最終檔名之前就報錯，不留下任何檔案。"""
    import errno

    bundle = _bundle(tmp_path / "input", "linux")
    out_dir = tmp_path / "out"
    out_dir.mkdir()

    def _no_link(*_a, **_kw):
        raise OSError(errno.ENOTSUP, "hard link 不支援")

    monkeypatch.setattr(release_assets.os, "link", _no_link)
    monkeypatch.setattr(release_assets, "_renameat2_noreplace", lambda *_a: errno.ENOSYS, raising=False)
    monkeypatch.setattr(release_assets.os, "name", "posix")
    with pytest.raises(release_assets.ReleaseValidationError):
        release_assets.package_linux_bundle(bundle, out_dir)
    assert list(out_dir.iterdir()) == [], "拒絕交付後目的目錄必須乾淨"
