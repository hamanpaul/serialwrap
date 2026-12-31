"""Stage 3 T16-a2：`scripts/rust/mkbundle.sh --stage 3`（退役形狀的 B）與預發佈 context 的端到端驗收。

依 design-5b3-t16a §4（T16A-1/2/3/9/10/13/14）、§5.3 的 T-03～T-07、T-18，以及 §12（D5 (a)、D6 (b)、D10 (a)、D11 (b)）：

- T-03：`--plan-only` 不呼叫 cargo、不建立也不清除 `--out`，輸出 `bundle_plan` JSON；
- T-04：旗標組合不合法 → exit 2，不寫 `--out`；
- T-05／T-06：`--dev --stage 3` 的版本根形狀（沒有 `py/`、不建 venv）、manifest（`stage:"3"`、退役標記、
  `dev_build: true`）與 Stage 1 共同欄位逐值相等；
- T-07（U-26）：`--release-bundle --stage 3` 建出的 B（manifest 不帶 `dev_build`）與同版 Stage 1 Python 包經
  `scripts/rust/mk_ab_pair.py` 配對，並通過 T3 的 A／B 側驗證；
- T-18：以真實 B 與同版 A 配對包，經預發佈 context 檔、`stage:"3"` 的 L1.5 manifest、正式
  `ab_manifest.load_manifest` 與 `suites.run_side` 跑 1 個 bridge 案與 1 個 contract-blackbox 案，不需任何繞道。

需要 cargo 的列比照 `tests/test_rust_mkbundle.py` 的 `_require_cargo`；建包一律建在 pytest 暫存目錄。
`--release-bundle` 要求乾淨的 Git 工作樹，所以 T-07、T-18 在暫存目錄 `git clone` 目前 HEAD 的**已提交內容**後
於複本建包（不動主工作樹、不新增 `git worktree`）；實作者必須先 commit 才能驗這兩列。複本於測試結束整個移除。

本檔不匯入 `tests/stage3_fakes`：T-18 全程不以替身產生 A 或 B，也不在記憶體修改 manifest、不 monkeypatch `tools/stage3`。
"""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import jsonschema
import pytest

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

REPO = Path(__file__).resolve().parents[1]
MKBUNDLE = REPO / "scripts" / "rust" / "mkbundle.sh"
MK_AB_PAIR = REPO / "scripts" / "rust" / "mk_ab_pair.py"
RETIREMENT_METADATA = REPO / "packaging" / "python_daemon_retirement.json"
SCHEMA = REPO / "contracts" / "release_manifest.schema.json"
REQUIRED_CASES_LOCK_REL = "tests/acceptance/stage3_required_cases.lock.json"
EXIT_ITEM_ID = "S3-L15-RELEASE-AB-LINUX"
BUNDLE_VERSION = "1.0.0"                      # D5 (a)：以 --version-override 指定，repo 的 VERSION 不動
PRE_RC_TAG = "v1.0.0-rc.999"                   # 預發佈 context 的 rc_tag：只檢查格式，刻意避開真實 RC 序號

# 退役 bundle 的資產位置（crates/sw-cli/src/pairing.rs 的 RETIRED_*；D4 (a)）。
SKILL_REL = "assets/skill/SKILL.md"
SKILL_WINDOWS_REL = "assets/skill/SKILL_WINDOWS.md"
PROFILES_REL = "assets/profiles"

# T-18 挑選的兩個案例（理由見 test_stage3_b_l15_formal_path_e2e 的 docstring）。
BRIDGE_CASE = "sm-01-attach-to-ready"
BLACKBOX_CASE = "s24-mcu-rpc-shapes"

STAGE3_MANIFEST_KEYS = {
    "schema_version", "bundle_version", "stage", "created_at", "target", "git_revision",
    "contract_revision", "retirement", "components", "pairing",
}
STAGE3_DAEMON_KEYS = {"implementation", "version", "git_revision", "launcher", "code_fingerprint", "state_schema"}


def _require_cargo() -> None:
    if shutil.which("cargo") is None:
        if os.environ.get("SW_REQUIRE_CARGO") == "1":
            pytest.fail("SW_REQUIRE_CARGO=1 但找不到 cargo（證據不足，非 PASS）")
        pytest.skip("cargo 不存在（證據不足，非 PASS）")


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _compact(doc: Any) -> str:
    return json.dumps(doc, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def _mkbundle(args: list[str], *, env: dict[str, str] | None = None, cwd: Path = REPO,
              script: Path = MKBUNDLE, timeout: int = 3600) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(script), *args],
        capture_output=True,
        text=True,
        env=env,
        cwd=str(cwd),
        timeout=timeout,
        check=False,
    )


def _fake_toolchain(tmp_path: Path) -> tuple[dict[str, str], Path]:
    """PATH 前置會失敗的替身 cargo（比照 tests/test_rust_mkbundle.py 的作法）；回傳 env 與被呼叫的標記檔。"""
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    cargo_called = tmp_path / "cargo-called"
    (fake_bin / "rustc").write_text(
        "#!/bin/sh\nprintf 'host: x86_64-unknown-linux-gnu\\n'\n", encoding="utf-8",
    )
    (fake_bin / "cargo").write_text(
        "#!/bin/sh\n: > \"$SW_CARGO_CALLED\"\nexit 97\n", encoding="utf-8",
    )
    for name in ("rustc", "cargo"):
        (fake_bin / name).chmod(0o755)
    env = dict(os.environ, PATH=f"{fake_bin}{os.pathsep}{os.environ['PATH']}", SW_CARGO_CALLED=str(cargo_called))
    return env, cargo_called


def _expected_plan(stage: str, *, dev: bool) -> dict[str, Any]:
    """plan 的 bundle_plan 規則表（只涵蓋本檔用到的列：repo 目前的 metadata，且一律 dev）。"""
    retired = json.loads(RETIREMENT_METADATA.read_text(encoding="utf-8"))["retired"]
    assert isinstance(retired, bool)
    if stage == "3":
        return {
            "stage": "3",
            "retirement_applies": True,
            "publishable": retired and not dev,
            "candidate": not retired,
            "include_python_runtime": False,
            "include_python_cli_delegate": False,
            "daemon_implementation": "rust",
            "manifest_retirement": {"python_daemon": "removed"},
        }
    assert dev, "本檔的 1／2 列只在 dev 下驗（retired true＋非 dev 為 HARNESS_RETIREMENT_INCONSISTENT，屬 T-01）"
    return {
        "stage": stage,
        "retirement_applies": False,
        "publishable": False,
        "candidate": False,
        "manifest_retirement": None,
    }


# ---------------------------------------------------------------------------
# T-03、T-04：不需要 cargo
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("stage", ["1", "2", "3"])
def test_mkbundle_plan_only_never_builds(stage, tmp_path):
    """T-03：`--plan-only` exit 0、stdout 等於 bundle_plan JSON、cargo 呼叫數為 0、不建立也不清除 `--out`。"""
    env, cargo_called = _fake_toolchain(tmp_path)
    out = tmp_path / "plan-out"

    res = _mkbundle(["--dev", "--stage", stage, "--plan-only", "--out", str(out)], env=env)

    assert res.returncode == 0, f"--stage {stage} --plan-only 失敗（rc={res.returncode}）：{res.stderr.strip()}"
    expected = _expected_plan(stage, dev=True)
    assert res.stdout.strip() == _compact(expected), f"stdout 必須是 bundle_plan 的緊湊 JSON：{res.stdout!r}"
    assert len(res.stdout.strip().splitlines()) == 1
    assert not cargo_called.exists(), "--plan-only 不得呼叫 cargo"
    assert not out.exists(), "--plan-only 不得建立 --out"

    # 不清除：既有的非 mkbundle 目錄原封不動（一般建包會因「非空且非 mkbundle 建立」而 exit 2）。
    foreign = tmp_path / "foreign-out"
    foreign.mkdir()
    keep = foreign / "keep.txt"
    keep.write_text("不得被清除\n", encoding="utf-8")
    again = _mkbundle(["--dev", "--stage", stage, "--plan-only", "--out", str(foreign)], env=env)
    assert again.returncode == 0, again.stderr
    assert again.stdout.strip() == _compact(expected)
    assert sorted(path.name for path in foreign.iterdir()) == ["keep.txt"]
    assert keep.read_text(encoding="utf-8") == "不得被清除\n"
    assert not cargo_called.exists()


@pytest.mark.parametrize("case", ["sentinel", "stage4", "windows_target", "com0com", "com0com_fixture"])
def test_mkbundle_stage3_flag_conflicts(case, tmp_path):
    """T-04：旗標組合不合法 → exit 2，不寫 `--out`，也不呼叫 cargo。

    先以合法的 `--stage 3` 當對照（必須被接受），避免「Stage 3 根本不存在所以一律 exit 2」冒充通過。
    com0com 兩列用真的存在的 zip 路徑，避免由「zip 不存在」的既有檢查代為 exit 2；正式 Windows 包由
    `mkbundle-windows.ps1` 附 com0com，不受這條限制。
    """
    env, cargo_called = _fake_toolchain(tmp_path)
    control = _mkbundle(["--dev", "--stage", "3", "--plan-only", "--out", str(tmp_path / "control")], env=env)
    assert control.returncode == 0, f"對照組：--stage 3 必須是合法旗標值：{control.stderr.strip()}"

    out = tmp_path / "conflict-out"
    if case == "sentinel":
        args = ["--dev", "--stage", "3", "--delegate-sentinel", "--out", str(out)]
    elif case == "stage4":
        args = ["--dev", "--stage", "4", "--out", str(out)]
    elif case in ("com0com", "com0com_fixture"):
        archive = tmp_path / "com0com.zip"
        archive.write_bytes(b"placeholder")
        flag = "--with-com0com" if case == "com0com" else "--with-com0com-fixture"
        args = ["--dev", "--stage", "3", flag, str(archive), "--out", str(out)]
    else:
        args = ["--dev", "--stage", "3", "--target", "x86_64-pc-windows-msvc", "--out", str(out)]

    res = _mkbundle(args, env=env)

    assert res.returncode == 2, f"{case}：必須 exit 2（rc={res.returncode}，stderr={res.stderr.strip()!r}）"
    assert not out.exists(), f"{case}：不得寫 --out"
    assert not cargo_called.exists(), f"{case}：不得呼叫 cargo"
    if case == "sentinel":
        assert "--delegate-sentinel" in res.stderr, res.stderr
    elif case == "stage4":
        assert "--stage" in res.stderr and "3" in res.stderr, f"錯誤訊息必須列出支援的階段（含 3）：{res.stderr!r}"
    elif case in ("com0com", "com0com_fixture"):
        assert "--stage 3" in res.stderr and "com0com" in res.stderr, res.stderr
        assert str(tmp_path) not in res.stderr, f"拒絕文字不得含路徑：{res.stderr!r}"
    else:
        assert "P3-T17" in res.stderr, f"Windows target 沿用現行拒絕：{res.stderr!r}"


def _mini_repo(tmp_path: Path, *, retired: bool | None) -> Path:
    """只放 `mkbundle.sh`、`tools/stage3` 與退役 metadata 的最小 repo，讓 metadata 內容可由測試決定。

    `mkbundle.sh` 以自身位置推得 repo 根，所以複本會讀複本旁的 `packaging/python_daemon_retirement.json`。
    `retired is None` 表示不放 metadata 檔（不可讀）。真實 repo 的檔案一律不動。
    """
    root = tmp_path / "mini-repo"
    (root / "scripts" / "rust").mkdir(parents=True)
    shutil.copy2(MKBUNDLE, root / "scripts" / "rust" / "mkbundle.sh")
    (root / "tools").mkdir()
    shutil.copy2(REPO / "tools" / "__init__.py", root / "tools" / "__init__.py")
    shutil.copytree(
        REPO / "tools" / "stage3", root / "tools" / "stage3",
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc"),
    )
    (root / "packaging").mkdir()
    if retired is not None:
        (root / "packaging" / "python_daemon_retirement.json").write_text(
            json.dumps({"retired": retired, "schema_version": 1}), encoding="utf-8",
        )
    (root / "VERSION").write_text(f"{BUNDLE_VERSION}\n", encoding="utf-8")
    return root


@pytest.mark.parametrize("case", [
    "release_stage1_retired",
    "release_stage2_retired",
    "dev_stage2_metadata_unreadable",
    "dev_stage2_retired_allowed",
    "dev_stage3_retired_allowed",
])
def test_mkbundle_ordinary_build_applies_bundle_plan(case, tmp_path):
    """審查回歸（T16A-1／T16A-2）：一般建包也依 bundle_plan 規則表守門，不只 `--plan-only`。

    退役 metadata 為 `retired: true` 時，「1A～2.4、非 dev」的正式建包必須在 cargo、git 工作樹檢查與 `--out` 寫入之前
    以 `HARNESS_RETIREMENT_INCONSISTENT` exit 2；metadata 不可讀同樣 fail-closed。規則表的其餘列（dev 建置、Stage 3）
    必須放行，所以兩個「allowed」列要求能走到 cargo——避免「一律拒絕」冒充通過。
    """
    env, cargo_called = _fake_toolchain(tmp_path)
    out = tmp_path / "plan-gated-out"
    retired = None if case == "dev_stage2_metadata_unreadable" else True
    script = _mini_repo(tmp_path, retired=retired) / "scripts" / "rust" / "mkbundle.sh"

    if case.startswith("release_"):
        stage = "1" if "stage1" in case else "2"
        args = ["--release-bundle", "--stage", stage, "--profile", "release", "--out", str(out)]
    elif case == "dev_stage3_retired_allowed":
        args = ["--dev", "--stage", "3", "--out", str(out)]
    else:
        args = ["--dev", "--stage", "2", "--out", str(out)]

    res = _mkbundle(args, env=env, script=script, cwd=tmp_path)

    if case.endswith("_allowed"):
        assert cargo_called.exists(), f"{case}：規則表放行的組合必須走到 cargo（rc={res.returncode}，stderr={res.stderr.strip()!r}）"
        assert "HARNESS_RETIREMENT_INCONSISTENT" not in res.stderr, res.stderr
        return
    assert res.returncode == 2, f"{case}：必須 exit 2（rc={res.returncode}，stderr={res.stderr.strip()!r}）"
    assert "HARNESS_RETIREMENT_INCONSISTENT" in res.stderr, res.stderr
    assert str(tmp_path) not in res.stderr, f"{case}：錯誤文字不得含絕對路徑：{res.stderr!r}"
    assert res.stdout == "", f"{case}：失敗時 stdout 不得有輸出：{res.stdout!r}"
    assert not cargo_called.exists(), f"{case}：不得呼叫 cargo"
    assert not out.exists(), f"{case}：不得寫 --out"


# ---------------------------------------------------------------------------
# T-05、T-06：`--dev --stage 3` 的真實建包（需要 cargo）
# ---------------------------------------------------------------------------


class _LazyBuilds:
    """模組內共用的 dev bundle；建置失敗以 AssertionError 在使用它的測試內呈現（不是 fixture 錯誤）。"""

    def __init__(self, root: Path) -> None:
        self.root = root
        self._stage3: Path | None = None
        self._stage1: Path | None = None
        self._failures: dict[str, str] = {}

    def _build(self, key: str, args: list[str], out: Path) -> Path:
        # 失敗也快取：同一模組內其他列直接重述同一個失敗，不重跑一次完整 cargo 建置。
        if key in self._failures:
            raise AssertionError(self._failures[key])
        try:
            res = _mkbundle([*args, "--out", str(out)])
            assert res.returncode == 0, (
                f"mkbundle.sh {' '.join(args)} 失敗（rc={res.returncode}）：{res.stderr.strip()[-2000:]}"
            )
            printed = res.stdout.strip()
            assert len(printed.splitlines()) == 1 and Path(printed).is_absolute(), f"成功時 stdout 只輸出絕對目錄：{res.stdout!r}"
            assert Path(printed).resolve() == out.resolve()
        except AssertionError as exc:
            self._failures[key] = str(exc)
            raise
        return out

    def stage3_dev(self) -> Path:
        _require_cargo()
        if self._stage3 is None:
            self._stage3 = self._build(
                "stage3", ["--dev", "--stage", "3", "--version-override", BUNDLE_VERSION], self.root / "stage3 dev bundle",
            )
        return self._stage3

    def stage1_dev(self) -> Path:
        _require_cargo()
        if self._stage1 is None:
            self._stage1 = self._build(
                "stage1", ["--dev", "--stage", "1", "--version-override", BUNDLE_VERSION], self.root / "stage1 dev bundle",
            )
        return self._stage1


@pytest.fixture(scope="module")
def builds(tmp_path_factory) -> _LazyBuilds:
    return _LazyBuilds(tmp_path_factory.mktemp("t16a2-dev", numbered=False))


def _vdir(out: Path) -> Path:
    return out / "versions" / BUNDLE_VERSION


def _manifest(out: Path) -> dict[str, Any]:
    return json.loads((_vdir(out) / "release-manifest.json").read_text(encoding="utf-8"))


def _regular_files(root: Path) -> set[str]:
    return {path.relative_to(root).as_posix() for path in root.rglob("*") if path.is_file() or path.is_symlink()}


def _assert_stage3_manifest(manifest: dict[str, Any], vdir: Path, *, dev: bool) -> None:
    """退役形狀 manifest 的共同斷言；dev 建置帶 `dev_build: true`，release 建置不帶這個鍵（D11 (b)）。"""
    assert set(manifest) == STAGE3_MANIFEST_KEYS | ({"dev_build"} if dev else set()), sorted(manifest)
    if dev:
        assert manifest["dev_build"] is True
    else:
        assert "dev_build" not in manifest, "release 建置的 manifest 不得帶 dev_build 鍵"
    assert manifest["stage"] == "3"
    assert manifest["retirement"] == {"python_daemon": "removed"}
    assert manifest["bundle_version"] == BUNDLE_VERSION
    assert manifest["pairing"] == {"rule": "exact", "cli_version": BUNDLE_VERSION, "daemon_version": BUNDLE_VERSION}

    components = manifest["components"]
    assert set(components) == {"cli", "daemon", "assets", "supervisor"} | (set() if dev else {"share"}), "退役 manifest 不得有 python_cli_delegate"
    assert "python_cli_delegate" not in components
    daemon = components["daemon"]
    assert set(daemon) == STAGE3_DAEMON_KEYS, f"daemon 只有 rust launcher 與 code_fingerprint：{sorted(daemon)}"
    assert daemon["implementation"] == "rust"
    assert daemon["version"] == BUNDLE_VERSION
    assert daemon["launcher"] == {"path": "bin/serialwrapd", "sha256": _sha256(vdir / "bin" / "serialwrapd")}
    for key in ("entry", "runtime", "package"):
        assert key not in daemon
    assert components["cli"]["implementation"] == "rust"
    assert components["cli"]["version"] == BUNDLE_VERSION
    assert components["cli"]["path"] == "bin/serialwrap"
    assert components["cli"]["sha256"] == _sha256(vdir / "bin" / "serialwrap")
    # 分享連線端只隨正式套件出貨；manifest 宣告的就是版本根內那一支。
    helper = "bin/serialwrap-share-client"
    assert (vdir / helper).exists() != dev
    if not dev:
        assert components["share"] == {"helper": {"path": helper, "sha256": _sha256(vdir / helper)}}

    jsonschema.Draft202012Validator(json.loads(SCHEMA.read_text(encoding="utf-8"))).validate(manifest)


def test_mkbundle_stage3_bundle_shape(builds):
    """T-05：`--dev --stage 3 --version-override 1.0.0` 的版本根、manifest、SHA256SUMS 與 CLI 指紋。"""
    out = builds.stage3_dev()
    vdir = _vdir(out)
    manifest = _manifest(out)
    _assert_stage3_manifest(manifest, vdir, dev=True)

    # 版本根：只有兩支執行檔、D4 (a) 的資產檔、第三方授權清單（v053 M7）、release-manifest.json 與 SHA256SUMS；沒有 py/、不建 venv。
    assert not (vdir / "py").exists(), "Stage 3 版本根不得有 py/"
    for path in out.rglob("*"):
        assert not {"py", "venv", ".venv", "site-packages", "__pycache__"} & set(path.relative_to(out).parts), path
        assert path.suffix != ".py", f"退役 bundle 不得出貨 Python 檔：{path.relative_to(out)}"
    profiles_src = REPO / "sw_core" / "assets" / "profiles"
    profile_files = {f"{PROFILES_REL}/{path.relative_to(profiles_src).as_posix()}"
                     for path in profiles_src.rglob("*") if path.is_file()}
    assert profile_files, "來源 profiles 不得為空"
    assert _regular_files(vdir) == {
        "bin/serialwrap", "bin/serialwrapd", "release-manifest.json", "SHA256SUMS", SKILL_REL, SKILL_WINDOWS_REL,
        "THIRD-PARTY-LICENSES.txt",
    } | profile_files
    assert not any(path.is_symlink() for path in vdir.rglob("*"))

    # 資產位元組取自 repo，manifest 的資產與監管雜湊與演算法相同（P-8 共同欄位的來源）。
    assert (vdir / SKILL_REL).read_bytes() == (REPO / "sw_core" / "assets" / "skill" / "SKILL.md").read_bytes()
    assert (vdir / SKILL_WINDOWS_REL).read_bytes() == (REPO / "sw_core" / "assets" / "skill" / "SKILL_WINDOWS.md").read_bytes()
    for rel in profile_files:
        source = profiles_src / rel[len(PROFILES_REL) + 1:]
        assert (vdir / rel).read_bytes() == source.read_bytes(), rel
    from sw_core import release_manifest as rm

    assets = manifest["components"]["assets"]
    assert assets["skill_sha256"] == _sha256(vdir / SKILL_REL)
    assert assets["skill_windows_sha256"] == _sha256(vdir / SKILL_WINDOWS_REL)
    assert assets["profiles_sha256"] == rm.tree_sha256(str(vdir / PROFILES_REL))

    # 外層入口 symlink 沿用現行佈局（T16A-3）。
    for name in ("serialwrap", "serialwrapd"):
        link = out / "bin" / name
        assert link.is_symlink() and link.resolve() == (vdir / "bin" / name).resolve(), name
    assert (out / ".mkbundle-owner").is_file()

    # SHA256SUMS 涵蓋版本根內全部一般檔（不含兩個根 metadata），依 relpath 排序且雜湊相符。
    sums = (vdir / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
    listed: list[str] = []
    for line in sums:
        digest, sep, rel = line.partition("  ")
        assert sep and len(digest) == 64, f"SHA256SUMS 列格式須為 `<sha256>  <relpath>`：{line!r}"
        assert _sha256(vdir / rel) == digest, f"SHA256SUMS 與實際檔案不符：{rel}"
        listed.append(rel)
    assert listed == sorted(listed, key=lambda item: item.encode("utf-8"))
    assert set(listed) == _regular_files(vdir) - {"SHA256SUMS", "release-manifest.json"}

    # 編譯期指紋：`bin/serialwrap --version` 的指紋等於 sha256(bin/serialwrapd) 前 12 碼，也等於 manifest 的值。
    fingerprint = _sha256(vdir / "bin" / "serialwrapd")[:12]
    assert manifest["components"]["daemon"]["code_fingerprint"] == fingerprint
    version = subprocess.run(
        [str(vdir / "bin" / "serialwrap"), "--version"],
        cwd=str(REPO), capture_output=True, text=True, timeout=30, check=False,
    )
    assert version.returncode == 0, version.stderr
    assert version.stdout.strip() == f"serialwrap {BUNDLE_VERSION} (code {fingerprint})"


def test_mkbundle_stage3_shared_fields_match_stage1(builds):
    """T-06：同一 checkout 建 Stage 1 與 Stage 3，P-8 的四個共同欄位逐值相等。

    先建 Stage 3 再建 Stage 1：實作前 Stage 3 的建置先失敗，不會白白做一次 Stage 1 的 cargo 建置。
    """
    stage3 = _manifest(builds.stage3_dev())
    stage1 = _manifest(builds.stage1_dev())

    assert stage3["contract_revision"] == stage1["contract_revision"]
    assert stage3["target"] == stage1["target"]
    assert stage3["components"]["assets"] == stage1["components"]["assets"]
    assert stage3["components"]["supervisor"] == stage1["components"]["supervisor"]


# ---------------------------------------------------------------------------
# T-07、T-18：`--release-bundle --stage 3` 的真實 B、同版 A 配對包與正式路徑（需要 cargo，耗時長）
# ---------------------------------------------------------------------------


def _git(*args: str, cwd: Path = REPO) -> str:
    res = subprocess.run(["git", "-C", str(cwd), *args], capture_output=True, text=True, timeout=300, check=False)
    assert res.returncode == 0, f"git {' '.join(args)} 失敗：{res.stderr.strip()}"
    return res.stdout


class _ReleaseWorld:
    """乾淨複本、正式候選 B（Stage 3 release）、同版 A 配對包與 bridge 自測報告；於使用它的測試內惰性建立。"""

    def __init__(self, root: Path) -> None:
        self.root = root
        self.src = root / "src"
        self.b_out = root / "b-out"
        # T3 的 loader 要求 A、B 兩側的 bundle 目錄同層且名稱為 `A`、`B`（G1 的擺法）；B 為 mkbundle 的版本根。
        self.bundles = root / "bundles"
        self.a_root = self.bundles / "A"
        self.b_root = self.bundles / "B"
        self.timings: dict[str, float] = {}
        self._built = False
        self._failure: str | None = None
        self._selftest: Path | None = None

    def build(self) -> "_ReleaseWorld":
        if self._built:
            return self
        _require_cargo()
        if self._failure is not None:
            # 失敗也快取：T-07 失敗後 T-18 不再重跑一次完整建置。
            raise AssertionError(self._failure)
        try:
            self._build()
        except AssertionError as exc:
            self._failure = str(exc)
            raise
        self._built = True
        return self

    def _build(self) -> None:
        # 本檔驗的是「已提交的內容」：工作樹有未提交的已追蹤變更時，複本不含它們，結果不代表目前的檔案。
        assert _git("status", "--porcelain", "--untracked-files=no") == "", (
            "T-07／T-18 在乾淨複本建包，只涵蓋已提交內容；請先 commit 已追蹤檔的變更再執行"
        )
        # `--release-bundle` 要求乾淨工作樹（含未追蹤檔）：在暫存目錄複製目前 HEAD 的已提交內容，不動主工作樹。
        shutil.rmtree(self.src, ignore_errors=True)
        _git("clone", "--quiet", "--local", str(REPO), str(self.src), cwd=self.root)
        assert _git("rev-parse", "HEAD", cwd=self.src) == _git("rev-parse", "HEAD"), "複本 HEAD 必須等於目前 HEAD"
        self._commit_pre_retirement_metadata()
        assert _git("status", "--porcelain", "--untracked-files=all", cwd=self.src) == "", "複本必須是乾淨工作樹"

        started = time.monotonic()
        res = _mkbundle(
            ["--release-bundle", "--stage", "3", "--profile", "release", "--version-override", BUNDLE_VERSION,
             "--out", str(self.b_out)],
            cwd=self.src, script=self.src / "scripts" / "rust" / "mkbundle.sh",
        )
        self.timings["build_b_s"] = time.monotonic() - started
        assert res.returncode == 0, f"release Stage 3 建包失敗（rc={res.returncode}）：{res.stderr.strip()[-2000:]}"
        self.bundles.mkdir()
        shutil.copytree(_vdir(self.b_out), self.b_root, symlinks=True)

        started = time.monotonic()
        pair = subprocess.run(
            [sys.executable, str(MK_AB_PAIR), "--candidate", str(self.b_root), "--repo", str(self.src),
             "--out", str(self.a_root)],
            capture_output=True, text=True, cwd=str(REPO), timeout=3600, check=False,
        )
        self.timings["build_a_s"] = time.monotonic() - started
        assert pair.returncode == 0, (
            f"mk_ab_pair 失敗（rc={pair.returncode}）：{pair.stdout.strip()[-800:]} {pair.stderr.strip()[-1200:]}"
        )

    def _commit_pre_retirement_metadata(self) -> None:
        """repo 已退役時，在複本多做一個只把 ``retired`` 改回 false 的 commit。

        同版 Python 包（A 側）只能由退役前的來源樹建出：退役後規則表不放行 Stage 1 的正式建包，那是正確行為
        （由 `test_mkbundle_ordinary_build_applies_bundle_plan` 驗）。B 也由同一個 commit 建，配對工具才會接受兩側。
        """
        rel = RETIREMENT_METADATA.relative_to(REPO).as_posix()
        path = self.src / rel
        metadata = json.loads(path.read_text(encoding="utf-8"))
        if metadata["retired"] is False:
            return
        head = _git("rev-parse", "HEAD", cwd=self.src).strip()
        path.write_text(json.dumps({**metadata, "retired": False}, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        _git("-c", "user.name=test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false",
             "commit", "--quiet", "-m", "test: 退役前的來源樹", "--", rel, cwd=self.src)
        assert _git("rev-parse", "HEAD^", cwd=self.src).strip() == head
        assert _git("diff", "--name-only", "HEAD^", "HEAD", cwd=self.src).split() == [rel], "只能改退役 metadata"

    def selftest_report(self) -> Path:
        """以真實 bridge 自測（posix-pty 端點）產生合格報告；adapter 與 runner 要求它對本 repo 的工具樹合格。"""
        if self._selftest is None:
            out = self.root / "bridge-selftest"
            env = dict(os.environ, PYTHONPATH=str(REPO / "tools" / "uart_stdio_bridge" / "src"))
            started = time.monotonic()
            res = subprocess.run(
                [sys.executable, "-B", "-m", "uart_stdio_bridge", "selftest", "--endpoint", "posix-pty",
                 "--out", str(out)],
                capture_output=True, text=True, env=env, cwd=str(REPO), timeout=900, check=False,
            )
            self.timings["selftest_s"] = time.monotonic() - started
            report = out / "selftest-report.json"
            assert report.is_file(), f"bridge 自測沒有產生報告（rc={res.returncode}）：{res.stderr.strip()[-1200:]}"
            assert json.loads(report.read_text(encoding="utf-8")).get("verdict") == "PASS", "bridge 自測必須 PASS"
            # adapter 與 func-test runner 依賴的是 `evaluate_bridge_eligibility`（工具樹、核准 revision、平台）。
            check = subprocess.run(
                [sys.executable, "-B", "-c",
                 "import sys, runner; print(runner.evaluate_bridge_eligibility(sys.argv[1]))", str(report)],
                capture_output=True, text=True, cwd=str(REPO), timeout=120, check=False,
                env=dict(os.environ, PYTHONPATH=str(REPO / "func-test")),
            )
            assert check.stdout.strip() == "('PASS', True)", (
                f"bridge 自測報告對目前工具樹不具資格：{check.stdout.strip()} {check.stderr.strip()[-600:]}"
            )
            self._selftest = report
        return self._selftest

    def cleanup(self) -> None:
        shutil.rmtree(self.src, ignore_errors=True)
        assert not self.src.exists(), "臨時乾淨複本必須在測試結束時移除"


@pytest.fixture(scope="module")
def release_world(tmp_path_factory):
    world = _ReleaseWorld(tmp_path_factory.mktemp("t16a2-release", numbered=False))
    try:
        yield world
    finally:
        world.cleanup()


def _read_manifest(root: Path) -> dict[str, Any]:
    return json.loads((root / "release-manifest.json").read_text(encoding="utf-8"))


def _write_json(path: Path, doc: Any) -> Path:
    path.write_text(json.dumps(doc, ensure_ascii=False, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    return path


def _write_l15_manifest(world: _ReleaseWorld, out_dir: Path, *, case_ids: list[str], context: Path, run_id: str) -> Path:
    """依凍結 repo 與真實 A／B 寫 `stage:"3"` 的 L1.5 manifest；欄位照 G1 試跑的 manifest 工具，但 stage 與 context 為正式值。"""
    import yaml
    from tools.stage3 import ab_manifest
    from tools.stage3.suites import contract_blackbox as blackbox

    def frozen(rel: str) -> dict[str, str]:
        return {"path": rel, "sha256": _sha256(REPO / rel)}

    lock = json.loads((REPO / REQUIRED_CASES_LOCK_REL).read_text(encoding="utf-8"))
    required_case_set = lock["exits"][EXIT_ITEM_ID]["linux"]["required_case_set"]
    rows = {row["case_id"]: row for row in yaml.safe_load((REPO / "tests/acceptance/cases.yaml").read_text(encoding="utf-8"))["cases"]}
    for case_id in case_ids:
        assert case_id in rows, f"案例不在凍結 cases.yaml：{case_id}"

    trees: list[str] = []
    for rel in ("tools/stage3", "tools/uart_stdio_bridge", "func-test", *blackbox.FROZEN_TEST_TREES):
        if rel not in trees:
            trees.append(rel)
    tools = [{"path": rel, "tree_sha256": ab_manifest._tree_sha256(REPO / rel)} for rel in trees]
    tools += [frozen(rel) for rel in blackbox.FROZEN_TEST_FILES]
    tools.append(frozen(blackbox.RULES_FILE))

    def side(label: str, role: str, bundle: Path) -> dict[str, Any]:
        cli = str(bundle / "bin" / "serialwrap")
        return {
            "label": label,
            "role": role,
            "bundle_dir": str(bundle),
            "release_manifest": {"path": str(bundle / "release-manifest.json"), "sha256": _sha256(bundle / "release-manifest.json")},
            "cli_exe": cli,
            "daemon_exe": str(bundle / "bin" / "serialwrapd"),
            "activate_argv": [cli, "setup"],
            "deactivate_argv": [cli, "setup", "--rollback"],
        }

    selftest = world.selftest_report()
    lock_sha = _sha256(REPO / REQUIRED_CASES_LOCK_REL)
    doc = {
        "schema_version": 1,
        "run_id": run_id,
        "layer": "l1.5",
        "platform": "linux",
        "stage": "3",
        "exit_item_id": EXIT_ITEM_ID,
        "exit_catalog_sha256": _sha256(REPO / "tests/acceptance/stage_exits.json"),
        "required_cases_lock": {"path": REQUIRED_CASES_LOCK_REL, "sha256": lock_sha},
        "required_cases_sha256": lock_sha,
        "contract_revision": _git("rev-parse", "HEAD:contracts").strip(),
        "case_list": frozen("tests/acceptance/cases.yaml"),
        "case_lock": frozen("tests/acceptance/cases.lock.json"),
        "required_case_set": required_case_set,
        "case_ids": sorted(case_ids),
        "tools": tools,
        "allowed_differences": frozen("contracts/behavior_changes.yaml"),
        "candidate_context": {"path": str(context), "sha256": _sha256(context)},
        "acceptance": None,
        "profile_files": [],
        "seed": 0,
        "platform_settings": {},
        "dut": {"kind": "local-process", "transport": "posix-pty", "com_pair": None, "image": None,
                "image_digest": None, "boards": [], "reset_argv": [], "fingerprint_argv": [],
                "expected_fingerprint": {}},
        "authorization": {"allow_destructive": False, "decision_ref": None, "boards": []},
        "test_device_allowlist": [],
        "sides": [side("A", "baseline", world.a_root), side("B", "candidate", world.b_root)],
        "suite": {"adapter": "l15_functest", "timeout_s": 3600,
                  "selftest_report": {"path": str(selftest), "sha256": _sha256(selftest)},
                  "testbed_template": None, "realhw_config_template": None, "tier": None, "extra_args": []},
        "endpoint": None,
        "release": {"timeout_s": 120, "poll_s": 1, "endpoints": [], "device_paths": [], "lock_paths": [],
                    "device_open_probe": True, "accept_unreadable_holders": False},
        "reverify": {"enabled": False, "order": ["B", "A"]},
        "failure_retention": None,
    }
    return _write_json(out_dir / "ab-manifest.json", doc)


def _residual_processes(prefixes: list[str]) -> list[str]:
    """以 /proc/<pid>/exe 找 exe 落在指定目錄下的殘留行程（不用 pgrep -f／pkill -f）。"""
    found: list[str] = []
    for name in os.listdir("/proc"):
        if not name.isdigit() or int(name) == os.getpid():
            continue
        try:
            exe = os.readlink(f"/proc/{name}/exe")
        except OSError:
            continue
        if any(exe == prefix or exe.startswith(prefix.rstrip("/") + "/") for prefix in prefixes):
            found.append(f"{name}:{exe}")
    return found


def test_stage3_b_interop_with_ab_pair(release_world, tmp_path, record_property):
    """T-07（U-26）：release 的 Stage 3 B ＋ 同版 Stage 1 Python 包經 `mk_ab_pair.py`，P-8 欄位相等、A 無退役標記、T3 驗證通過。"""
    world = release_world.build()
    for key, value in world.timings.items():
        record_property(key, f"{value:.1f}")
    b_manifest = _read_manifest(world.b_root)
    a_manifest = _read_manifest(world.a_root)

    # B 是 release 建置：退役形狀，且 manifest 沒有 dev_build 鍵（D11 (b)：T3 會拒收帶這個鍵的 B）。
    _assert_stage3_manifest(b_manifest, world.b_root, dev=False)

    # P-8：四個共同欄位逐值相等；A 沒有退役標記。
    assert a_manifest["contract_revision"] == b_manifest["contract_revision"]
    assert a_manifest["target"] == b_manifest["target"]
    assert a_manifest["components"]["assets"] == b_manifest["components"]["assets"]
    assert a_manifest["components"]["supervisor"] == b_manifest["components"]["supervisor"]
    assert "retirement" not in a_manifest
    assert a_manifest["stage"] != "3"
    assert a_manifest["bundle_version"] == b_manifest["bundle_version"] == BUNDLE_VERSION

    # T3 的 A／B 側驗證：正式 loader 接受這對 A／B（含「A 不得是退役形狀」與「B 不得是 dev 建置」兩條），
    # 且兩側 bundle 的每個宣告檔都存在、雜湊相符。context 檔依 T16A-14 的取法就地寫出，不經本專案的 context 工具。
    from tools.stage3 import ab_manifest

    run_id = "t16a2-interop-1"
    context = _write_json(tmp_path / "run-context.json", {
        "artifact_id": _sha256(world.b_root / "release-manifest.json"),
        "required_cases_sha256": _sha256(REPO / REQUIRED_CASES_LOCK_REL),
        "archive_sha256": _sha256(world.b_root / "SHA256SUMS"),
        "candidate_round_id": hashlib.sha256(f"pre-rc:{run_id}".encode("utf-8")).hexdigest()[:32],
        "rc_tag": PRE_RC_TAG,
        "platform": "linux",
        "run_id": run_id,
    })
    manifest_path = _write_l15_manifest(world, tmp_path, case_ids=[BLACKBOX_CASE], context=context, run_id=run_id)
    m = ab_manifest.load_manifest(manifest_path, repo_root=REPO)
    assert m.stage == "3"
    assert ab_manifest.verify_bundle(world.a_root, a_manifest, label="A") == []
    assert ab_manifest.verify_bundle(world.b_root, b_manifest, label="B") == []


def test_stage3_b_l15_formal_path_e2e(release_world, tmp_path, record_property):
    """T-18（T16A-13）：真實 Stage 3 B 不靠任何繞道，經正式 loader 與 `suites.run_side` 跑通 L1.5。

    步驟：乾淨複本以 `--release-bundle --stage 3` 建真實 B → `mk_ab_pair.py` 建同版 A 配對包 → bridge 自測報告 →
    `retirement pre-rc-context` 寫 context 檔 → 寫 `stage:"3"`、`layer:"l1.5"` 的 manifest → 正式
    `ab_manifest.load_manifest` → `dut_state.fresh_instance` 建 B 側實例 → `suites.run_side` 跑 1 個 bridge 案與
    1 個 contract-blackbox 案 → `verify_run_identity`。全程不以 `stage3_fakes` 產生 A 或 B、不在記憶體修改
    manifest、不 monkeypatch `tools/stage3`，也不需要證據索引或 Windows 產物。

    案例挑選（皆不需外部資源，只用 PTY 假 target 與拋棄式 daemon，env 與 socket 完全隔離，不受本機 production
    daemon 影響，預期數秒內完成；實測時間於實作段記錄）：
    - bridge：`sm-01-attach-to-ready`（func-test）——attach 到 READY 再執行一個命令，是從 launcher 起 Rust daemon
      到 CLI 下命令的最短完整路徑，沒有重啟、破壞性動作或硬體前置；
    - contract-blackbox：`s24-mcu-rpc-shapes`（`test_patterns_exact_bytes`）——只需起一個無 session 的 daemon，
      以 RPC 與 CLI 比對 `mcu.patterns` 的位元組，不需 PTY target、不需 test-fakes（release B 沒有編入）。
    """
    from tools.stage3 import ab_manifest, dut_state, jsonio, proc, release_check, suites

    worktrees_before = _git("worktree", "list", "--porcelain")

    world = release_world.build()
    for key, value in world.timings.items():
        record_property(key, f"{value:.1f}")
    b_manifest_path = world.b_root / "release-manifest.json"

    # 預發佈 context 檔：由工具依真實 B 寫出（T16A-14）。
    run_id = "t16a2-formal-path-1"
    context = tmp_path / "run-context.json"
    tool = subprocess.run(
        [sys.executable, "-B", "-m", "tools.stage3", "retirement", "pre-rc-context",
         "--bundle", str(world.b_root), "--platform", "linux", "--run-id", run_id,
         "--rc-tag", PRE_RC_TAG, "--out", str(context)],
        capture_output=True, text=True, cwd=str(REPO), timeout=300, check=False,
    )
    assert tool.returncode == 0, f"pre-rc-context 失敗（rc={tool.returncode}）：{tool.stderr.strip()}"
    assert context.is_file()

    # manifest：`stage:"3"` 的 L1.5，candidate_context 指向該檔；經正式 loader 載入，沒有任何記憶體修改。
    manifest_path = _write_l15_manifest(world, tmp_path, case_ids=[BRIDGE_CASE, BLACKBOX_CASE], context=context, run_id=run_id)
    m = ab_manifest.load_manifest(manifest_path, repo_root=REPO)
    assert m.stage == "3" and m.layer == "l1.5"
    assert m.candidate_context is not None and m.candidate_context_doc is not None
    assert m.candidate_context_doc["artifact_id"] == _sha256(b_manifest_path)
    assert m.candidate_context.sha256 == _sha256(context)

    side = m.sides[1]
    assert side.role == "candidate"
    trees_before = {"bundle_tree_sha256": ab_manifest.bundle_tree_sha256(side.bundle_dir),
                    "runtime_tree_sha256": ab_manifest.runtime_tree_sha256(side.bundle_dir)}
    prefixes = [os.path.realpath(world.a_root), os.path.realpath(world.b_root)]

    inst = None
    try:
        inst = dut_state.fresh_instance(m, side, round=1, base_dir=tmp_path / "instances", base_env=dict(os.environ))
        prefixes.append(os.path.realpath(inst.root))
        started = time.monotonic()
        suite_run = suites.run_side(
            m, side, inst,
            run=proc.run_cmd, spawn=proc.spawn, now=jsonio.utc_now_iso,
            probe=release_check.default_probe(), not_before=release_check.boot_ticks_now(), clock=time.monotonic,
        )
        record_property("run_side_s", f"{time.monotonic() - started:.1f}")
        notes = list(suite_run.notes)
        assert suite_run.status != "INFRA_ERROR", f"兩案都不得是 INFRA_ERROR：{suite_run.status} {notes}"
        assert not any("run context unavailable" in note for note in notes), notes

        # 逐案判定：合併後的 FAIL 可能蓋住另一案的 INFRA，所以每案都要有身分列（確實執行過），
        # 且沒有任何 note 提到該案（adapter 只對 INFRA 類狀況寫以案例 id 起頭的 note）。
        rows = list(suite_run.identity["runs"])
        assert {row["case_id"] for row in rows} == {BRIDGE_CASE, BLACKBOX_CASE}, f"兩案都必須有身分列：{rows}"
        for case_id in (BRIDGE_CASE, BLACKBOX_CASE):
            assert [note for note in notes if case_id in note] == [], f"{case_id} 不得有 INFRA 類 note：{notes}"

        violations = suites.verify_run_identity(m, side, suite_run, expected_trees=trees_before)
        assert violations == [], violations
        for row in rows:
            assert row["artifacts"]["daemon"]["implementation"] == "rust"
            assert row["stage3_context"]["sha256"] == _sha256(context)
    finally:
        if inst is not None:
            dut_state.cleanup_instance(inst)

    # 不留殘留行程（以 /proc/<pid>/exe 判定）；臨時複本不新增 git worktree。
    assert _residual_processes(prefixes) == []
    assert _git("worktree", "list", "--porcelain") == worktrees_before
