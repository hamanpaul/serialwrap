"""安裝包第三方授權清單的守門（v053 裁決 M7）。

提交的清單必須等於依目前 `Cargo.lock` 與套件原始碼重新產生的結果；套件增減、改版或全文被改動而清單沒更新時，
`check` 失敗，兩支建包腳本也就不會產出安裝包。
"""
from __future__ import annotations

import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/rust/third_party_licenses.py"
pytestmark = [pytest.mark.core_portable, pytest.mark.process_rpc]
PLATFORMS = ["linux", "windows"]


@pytest.fixture(autouse=True)
def _cargo_available():
    if shutil.which("cargo") is None:
        if os.environ.get("SW_REQUIRE_CARGO") == "1":
            pytest.fail("SW_REQUIRE_CARGO=1 但找不到 cargo（證據不足，非 PASS）")
        pytest.skip("cargo 不存在（證據不足，非 PASS）")


def _load():
    pytest.importorskip("tomllib")
    spec = importlib.util.spec_from_file_location("third_party_licenses", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _listed(platform: str, root: Path = ROOT) -> dict[tuple[str, str], str]:
    """清單「套件」一節列出的（名稱，版本）→ 該筆內容。"""
    text = (root / f"packaging/third-party/THIRD-PARTY-LICENSES-{platform}.txt").read_text(encoding="utf-8")
    section = re.search(r"=+ 套件（(\d+)）=+\n\n(.*?)\n\n=+ Rust 標準函式庫", text, re.S)
    entries = {tuple(entry.split("\n", 1)[0].split(" ")): entry for entry in section[2].split("\n\n")}
    assert len(entries) == int(section[1])
    return entries


@pytest.fixture()
def repo_copy(tmp_path: Path) -> Path:
    """只含產生清單所需檔案的複本，可任意修改。"""
    root = tmp_path / "repo"
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"):
        root.mkdir(exist_ok=True)
        shutil.copy2(ROOT / name, root / name)
    shutil.copytree(ROOT / "packaging/third-party", root / "packaging/third-party")
    # [patch.crates-io] 指向的第三方副本（v053 R1）：cargo 解析相依圖時需要它的 Cargo.toml 與目標檔。
    shutil.copytree(ROOT / "vendor", root / "vendor")
    for manifest in (ROOT / "crates").glob("*/Cargo.toml"):
        crate = root / "crates" / manifest.parent.name
        crate.mkdir(parents=True)
        shutil.copy2(manifest, crate / "Cargo.toml")
        # cargo 只要求目標檔存在，不編譯。
        for source in manifest.parent.rglob("*.rs"):
            stub = crate / source.relative_to(manifest.parent)
            stub.parent.mkdir(parents=True, exist_ok=True)
            stub.touch()
    return root


@pytest.mark.parametrize("platform", PLATFORMS)
def test_committed_list_is_current(platform):
    done = subprocess.run([sys.executable, "-B", str(SCRIPT), "check", "--platform", platform],
                          cwd=ROOT, capture_output=True, text=True, encoding="utf-8", timeout=120)
    assert done.returncode == 0, done.stderr


def _optional_dependencies(package: dict) -> set[str]:
    return {dep["name"] for dep in package["dependencies"] if dep["optional"] and dep["kind"] is None}


def _active_optional_dependencies(package: dict, node: dict) -> set[str]:
    """這次解析實際啟用的可選相依。

    `cargo metadata` 的邊也包含沒有被任何已啟用特徵帶入的可選相依（例如 regex-automata 沒開 `perf-literal` 時的
    aho-corasick、memchr），沿著邊走會把根本沒連結的套件算進去；這裡依節點的已啟用特徵與 `dep:`／`相依/特徵` 寫法排除。
    """
    optional = _optional_dependencies(package)
    active: set[str] = set()
    for feature in node["features"]:
        specs = package["features"].get(feature, [])
        if feature in optional and not specs:
            active.add(feature)  # 沒有以 `dep:` 隱藏時，可選相依本身就是同名的隱含特徵
        for spec in specs:
            name = spec.removeprefix("dep:").split("/", 1)[0]
            if "?/" not in spec and name in optional:
                active.add(name)
    return active


@pytest.mark.parametrize(("platform", "target"), [
    ("linux", "x86_64-unknown-linux-gnu"), ("windows", "x86_64-pc-windows-gnu")])
def test_list_covers_the_dependency_graph(platform, target):
    """以 `cargo metadata` 的解析圖另算一次連結集合，不沿用產生程式的 `cargo tree`。"""
    done = subprocess.run(["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target],
                          cwd=ROOT, stdout=subprocess.PIPE, check=True, timeout=120)
    metadata = json.loads(done.stdout)
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    shipped = {"sw-cli", "sw-daemon", "sw-share"} | ({"sw-com0com-helper"} if platform == "windows" else set())
    pending = [ident for ident, package in packages.items() if package["name"] in shipped and package["source"] is None]
    assert len(pending) == len(shipped)
    linked = set()
    while pending:
        ident = pending.pop()
        # 程序巨集只在編譯期執行，不會連進執行檔；它的相依也一樣。
        if ident in linked or any("proc-macro" in target["kind"] for target in packages[ident]["targets"]):
            continue
        linked.add(ident)
        active = _active_optional_dependencies(packages[ident], nodes[ident])
        pending += [dep["pkg"] for dep in nodes[ident]["deps"]
                    if any(kind["kind"] is None for kind in dep["dep_kinds"])
                    and (packages[dep["pkg"]]["name"] not in _optional_dependencies(packages[ident])
                         or packages[dep["pkg"]]["name"] in active)]
    # vendor 副本沒有 registry 來源，但屬第三方套件，授權清單照列。
    vendored = (ROOT / "vendor").resolve()
    expected = {(packages[i]["name"], packages[i]["version"]) for i in linked
                if packages[i]["source"] or vendored in Path(packages[i]["manifest_path"]).resolve().parents}
    assert set(_listed(platform)) == expected


@pytest.mark.parametrize("platform", PLATFORMS)
def test_vendored_copy_is_listed_and_labelled_as_a_copy(platform):
    """fancy-regex 以 vendor 副本取代 registry 的同版套件：授權清單照列，來源註明是副本，校驗碼取上游 .crate。"""
    entry = _listed(platform)["fancy-regex", "0.16.2"]
    registry = json.loads((ROOT / "vendor/fancy-regex.upstream.json").read_text(encoding="utf-8"))
    assert f"校驗碼：{registry['crate_sha256']}\n" in entry
    assert "備註：本 repo 的副本（vendor/fancy-regex）" in entry and "只有 Cargo.toml 的特徵清單不同" in entry
    assert "授權：MIT" in entry


def test_platform_specific_packages():
    linux, windows = _listed("linux"), _listed("windows")
    assert "用於：serialwrap、serialwrap-share-client、serialwrapd" in linux["libc", "0.2.186"]
    assert "libc" not in {name for name, _ in windows}
    assert "windows-sys" not in {name for name, _ in linux}
    helper = {name for (name, _), entry in windows.items() if "sw-com0com-helper.exe" in entry}
    assert {"windows-sys", "crossbeam-channel"} <= helper
    for entries in (linux, windows):
        names = {name for name, _ in entries}
        # 只有測試或建置時使用的套件不在執行檔裡；本 repo 自己的套件不算第三方。
        assert not names & {"tempfile", "version_check"}
        assert not {name for name in names if name.startswith("sw-")}


@pytest.mark.parametrize("platform", PLATFORMS)
def test_every_package_has_its_license_text(platform):
    text = (ROOT / f"packaging/third-party/THIRD-PARTY-LICENSES-{platform}.txt").read_text(encoding="utf-8")
    bodies = dict(re.findall(r"^-{16} \[(L\d+)\] -{16}\n(.*?)(?=\n\n-{16} \[L|\Z)", text, re.S | re.M))
    used = set()
    for key, entry in _listed(platform).items():
        references = re.findall(r"\[(L\d+)\]", entry)
        assert any("WARRANT" in bodies[number].upper() and len(bodies[number]) >= 500 for number in references), key
        used |= set(references)
        assert re.search(r"校驗碼：[0-9a-f]{64}\n", entry), key
    assert used == set(bodies)
    assert not re.search(r"/home/|/Users/|[A-Z]:\\\\", text)


def _add_runtime_dependency(root: Path) -> None:
    """只在測試使用的 tempfile 變成 daemon 的正式相依；`Cargo.lock` 不變，只有重新展開相依才看得出來。"""
    manifest = root / "crates/sw-daemon/Cargo.toml"
    text = manifest.read_text(encoding="utf-8")
    assert "tempfile = { workspace = true }" in text.split("[dev-dependencies]")[1]
    manifest.write_text(text.replace("[dependencies]\n", "[dependencies]\ntempfile = { workspace = true }\n", 1),
                        encoding="utf-8")


def _drop_dependency(root: Path) -> None:
    path = root / "crates/sw-pal/Cargo.toml"
    path.write_text(path.read_text(encoding="utf-8").replace("libc = { workspace = true }\n", ""), encoding="utf-8")


def _edit_list(root: Path) -> None:
    path = root / "packaging/third-party/THIRD-PARTY-LICENSES-linux.txt"
    path.write_text(path.read_text(encoding="utf-8").replace("WITHOUT WARRANTY", "WITH WARRANTY", 1), encoding="utf-8")


def _remove_list(root: Path) -> None:
    (root / "packaging/third-party/THIRD-PARTY-LICENSES-linux.txt").unlink()


def test_unmodified_copy_passes(repo_copy):
    _load().check(repo_copy, "linux")


@pytest.mark.parametrize("change", [_add_runtime_dependency, _drop_dependency, _edit_list, _remove_list],
                         ids=lambda change: change.__name__.strip("_"))
def test_stale_list_is_rejected(repo_copy, change):
    module = _load()
    change(repo_copy)
    with pytest.raises(module.LicenseError):
        module.check(repo_copy, "linux")


@pytest.mark.parametrize("platform", PLATFORMS)
def test_lock_only_check_needs_no_cargo_but_follows_the_lock(repo_copy, platform, monkeypatch):
    module = _load()
    monkeypatch.setattr(module, "_cargo", lambda *args: pytest.fail("--lock-only 不得呼叫 cargo"))
    module.check(repo_copy, platform, lock_only=True)
    lock = repo_copy / "Cargo.lock"
    text = lock.read_text(encoding="utf-8")
    checksum = re.search(r'name = "memchr"\n.*?checksum = "([0-9a-f]{64})"', text, re.S)[1]
    lock.write_text(text.replace(checksum, "0" * 64), encoding="utf-8")
    with pytest.raises(module.LicenseError, match="Cargo.lock"):
        module.check(repo_copy, platform, lock_only=True)


@pytest.mark.parametrize("texts", [[], [("LICENSE", "See LICENSE-MIT.")]], ids=["none", "pointer_only"])
def test_package_without_license_text_is_rejected(monkeypatch, texts):
    module = _load()
    monkeypatch.setattr(module, "_license_texts", lambda directory: texts)
    with pytest.raises(module.LicenseError, match="授權全文"):
        module.render(ROOT, "linux")


@pytest.mark.parametrize("damage", ["text", "commit", "crate_sha256"])
def test_supplied_license_must_match_the_packaged_crate(repo_copy, damage):
    """發行檔沒附授權全文時才用補充檔；全文、套件校驗碼與上游 commit 任一不符就拒絕。"""
    module = _load()
    assert "commit b7e65f9a4c317494cce2d18ea02b3d6eaaea7985" in _listed("linux")["yasna", "0.5.2"]
    directory = repo_copy / "packaging/third-party/supplied/yasna-0.5.2"
    if damage == "text":
        (directory / "LICENSE-MIT").write_text("x" * 600, encoding="utf-8")
    else:
        entry = json.loads((directory / "SOURCE.json").read_text(encoding="utf-8"))
        entry[damage] = "0" * len(entry[damage])
        (directory / "SOURCE.json").write_text(json.dumps(entry), encoding="utf-8")
    with pytest.raises(module.LicenseError, match="補充授權檔"):
        module.render(repo_copy, "linux")


def test_bundle_scripts_check_before_touching_the_output():
    """清單不符時要在清空輸出目錄之前停止，並把核對過的同一份檔案放進版本根。"""
    linux = (ROOT / "scripts/rust/mkbundle.sh").read_text(encoding="utf-8")
    check = linux.index('third_party_licenses.py" check --platform "$LICENSE_PLATFORM"')
    assert linux.index('cargo "${CLI_BUILD_ARGS[@]}"') < check < linux.index('find "$OUT" -mindepth 1')
    assert 'cp "$REPO_ROOT/packaging/third-party/THIRD-PARTY-LICENSES-$LICENSE_PLATFORM.txt" ' \
           '"$VERSION_DIR/THIRD-PARTY-LICENSES.txt"' in linux

    windows = (ROOT / "scripts/rust/mkbundle-windows.ps1").read_text(encoding="utf-8-sig")
    check = windows.index("'third_party_licenses.py'), '--repo', $SourceRoot, 'check', '--platform', 'windows')")
    # 沒有 cargo 的預編執行檔路徑只核對 Cargo.lock 摘要；自行編譯時一定做完整比對。
    assert re.search(r"if \(\$PrebuiltBinDir\) \{ \$licenseArgs \+= '--lock-only' \}", windows)
    copy = windows.index("'packaging\\third-party\\THIRD-PARTY-LICENSES-windows.txt'")
    assert check < copy < windows.index("'manifest', '--version-dir'")


@pytest.mark.parametrize(
    ("platform", "targets", "binaries"),
    [
        ("linux", ("x86_64-unknown-linux-gnu",), {"sw-cli": "serialwrap", "sw-daemon": "serialwrapd", "sw-share": "serialwrap-share-client"}),
        (
            "windows",
            ("x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc"),
            {"sw-cli": "serialwrap.exe", "sw-daemon": "serialwrapd.exe", "sw-com0com-helper": "sw-com0com-helper.exe",
             "sw-share": "serialwrap-share.exe"},
        ),
    ],
)
def test_g8_binary_attribution_matches_independent_cargo_tree_per_binary(platform, targets, binaries):
    """G8／FR-proto-09：以獨立的單一執行檔 cargo tree 核對每個外部套件的「用於」歸屬，不得因合併 feature 錯標 sw-cli。"""
    module = _load()
    external = set(module.locked_packages(ROOT))
    expected_by_pkg: dict[tuple[str, str], set[str]] = {}
    line_re = re.compile(r"^(?P<name>[A-Za-z_][\w-]*) v(?P<version>\S+)(?: .*)?$")
    for target in targets:
        for crate, binary_name in binaries.items():
            done = subprocess.run(
                [
                    "cargo", "tree", "--offline", "--locked", "--target", target, "-p", crate,
                    "--edges", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}",
                ],
                cwd=ROOT,
                capture_output=True,
                text=True,
                encoding="utf-8",
                check=True,
                timeout=120,
            )
            for raw in done.stdout.splitlines():
                raw = raw.strip()
                if not raw:
                    continue
                matched = line_re.fullmatch(raw)
                assert matched is not None, f"無法解析 cargo tree 行：{raw!r}"
                key = (matched.group("name"), matched.group("version"))
                if key in external:
                    expected_by_pkg.setdefault(key, set()).add(binary_name)

    actual_by_pkg: dict[tuple[str, str], set[str]] = {}
    for key, entry in _listed(platform).items():
        used_match = re.search(r"^  用於：(.+)$", entry, re.M)
        assert used_match is not None, f"{key} 缺少「用於」列"
        actual_by_pkg[key] = set(used_match.group(1).split("、"))

    assert actual_by_pkg == expected_by_pkg
    daemon_bin = binaries["sw-daemon"]
    cli_bin = binaries["sw-cli"]
    for daemon_only in ("aho-corasick", "memchr"):
        matches = {k: v for k, v in actual_by_pkg.items() if k[0] == daemon_only}
        assert matches, f"預期 {daemon_only} 在清單內"
        for pkg_key, owners in matches.items():
            # 分享用執行檔自己的相依也會用到 memchr；這裡守的是主 CLI 不得被標上。
            assert owners - {binaries["sw-share"]} == {daemon_bin}, f"{pkg_key} 不應標給 {cli_bin}：{owners}"
