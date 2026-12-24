"""Stage 3 N2：同 CLI 的 A 配對包 builder 的測試替身（design-newwork §5）。

提供：

- 暫存 git repo（兩個 commit、tag ``v0.4.1``、已提交的 ``scripts/rust/mkbundle.sh`` 替身）；
- 合成的 Stage 1 Python bundle（版面比照 v0.5.1 正式 tarball 的 bundle 根，見 ``fakes_ab_pair_layout``）；
- 候選 B（以 ``stage3_fakes.make_bundle`` 合成，revision 改寫成暫存 repo 的 HEAD）；
- builder（``scripts/rust/mk_ab_pair.py``）的載入與同行程執行；
- 各種竄改、注入（複製後改寫、開檔攔截）、雜湊鏈改寫與 A/B manifest 嫁接的輔助函式。

本模組在 import 時不 import 任何被測模組：``scripts/rust/mk_ab_pair.py``、``tools.stage3.ab_pair_tree`` 一律在函式內
延遲載入，使各測試的紅燈是各自的失敗，而不是收集錯誤。所有子行程（git、直譯器）都集中在此模組內。
"""
from __future__ import annotations

import base64
import contextlib
import copy
import dataclasses
import hashlib
import importlib
import importlib.util
import io
import json
import os
import platform
import py_compile
import re
import shlex
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Callable, Iterator, Mapping, Sequence

import stage3_fakes as fakes
from fakes_ab_pair_layout import V051_EMPTY_DIRS, V051_FILES

REPO_ROOT = fakes.REPO_ROOT
BUILDER_PATH = REPO_ROOT / "scripts" / "rust" / "mk_ab_pair.py"
BASE_TAG = "v0.4.1"
HOST_VERSION = platform.python_version()
PY_MM = f"python{sys.version_info.major}.{sys.version_info.minor}"
SITE = f"py/lib/{PY_MM}/site-packages"
# 元資料檔：四個精確檔名（P-15）。
METADATA_FILES = ("SHA256SUMS", "ab-pair-tree.json", "ab-pair.json", "release-manifest.json")
PYYAML_VERSION = "6.0.3"
LEAK_MARKER = "LEAKED-ABS-PATH-9f3a"

_GIT_ENV = {
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_AUTHOR_NAME": "ab-pair-test",
    "GIT_AUTHOR_EMAIL": "ab-pair-test@example.invalid",
    "GIT_COMMITTER_NAME": "ab-pair-test",
    "GIT_COMMITTER_EMAIL": "ab-pair-test@example.invalid",
    "GIT_AUTHOR_DATE": "2026-12-01T00:00:00+00:00",
    "GIT_COMMITTER_DATE": "2026-12-01T00:00:00+00:00",
}


# ---------------------------------------------------------------- 基本工具


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return fakes.sha256_file(Path(path))


def write(path: Path, data: bytes | str, mode: int | None = None) -> Path:
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data.encode("utf-8") if isinstance(data, str) else data)
    if mode is not None:
        path.chmod(mode)
    return path


def read_json(path: Path) -> Any:
    return json.loads(Path(path).read_text(encoding="utf-8"))


def git(repo: Path, *args: str, check: bool = True) -> str:
    env = dict(os.environ)
    env.update(_GIT_ENV)
    result = subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True,
                            encoding="utf-8", env=env, check=check)
    return result.stdout.strip()


def code_fingerprint(sw_core_dir: Path) -> str | None:
    """以 repo 的 ``sw_core.version.compute_code_fingerprint`` 計算（獨立於 builder 的對照值）。"""
    from sw_core import version as sw_version

    return sw_version.compute_code_fingerprint(str(sw_core_dir))


# ---------------------------------------------------------------- 暫存 git repo


def mkbundle_stub(*, prebuilt: Path, calls_log: Path, mode: str) -> bytes:
    """已提交進暫存 repo 的 ``scripts/rust/mkbundle.sh`` 替身。

    ``ok``：把 ``prebuilt`` 複製成 ``<--out>/versions/<--version-override>``；``fail``：以 1 結束並在 stderr 印出
    含絕對路徑的訊息。每次被呼叫都把完整參數附加寫入 ``calls_log``（呼叫次數、參數都由此驗證）。
    """
    script = f"""#!/usr/bin/env bash
set -u
printf '%s\\n' "$*" >> {shlex.quote(str(calls_log))}
out=""
ver=""
while [ $# -gt 0 ]; do
  case "$1" in
    --out) out="$2"; shift 2 ;;
    --version-override) ver="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ {shlex.quote(mode)} = fail ]; then
  echo "mkbundle failed: /opt/{LEAK_MARKER}/mkbundle.log" >&2
  exit 1
fi
mkdir -p "$out/versions"
cp -a {shlex.quote(str(prebuilt))} "$out/versions/$ver"
"""
    return script.encode("utf-8")


def repo_files(*, meta_version: str, stub: bytes, head: bool) -> dict[str, bytes]:
    """暫存 repo 的檔案：base commit（v0.4.1）與 HEAD 只差 ``mod_a.py`` 與 ``SKILL.md`` 兩檔。"""
    return {
        ".gitignore": "# 位元組碼快取\n__pycache__/\n*.pyc\n".encode("utf-8"),
        "serialwrapd.py": b"def main():\n    return 0\n",
        "contracts/cli_help/_meta.json": (json.dumps(
            {"python_version": meta_version, "git_revision": "0" * 40}, sort_keys=True) + "\n").encode("utf-8"),
        "scripts/rust/mkbundle.sh": stub,
        "sw_core/__init__.py": '"""sw_core 測試套件。"""\n'.encode("utf-8"),
        "sw_core/marker_mod.py": b'def marker():\n    return "FROM_PY"\n',
        "sw_core/mod_a.py": b"VALUE = 2\n" if head else b"VALUE = 1\n",
        "sw_core/systemd_units.py": "# 測試用 systemd 定義\n".encode("utf-8"),
        "sw_core/event_engine/__init__.py": b"",
        "sw_core/event_engine/counter.py": b"COUNT = 0\n",
        "sw_core/assets/skill/SKILL.md": b"# skill v2\n" if head else b"# skill v1\n",
        "sw_core/assets/skill/SKILL_WINDOWS.md": b"# skill windows\n",
        "sw_core/assets/profiles/default.yaml": b"defaults: {}\n",
    }


def commit_files(repo: Path, files: Mapping[str, bytes], message: str) -> str:
    for rel, data in files.items():
        mode = 0o755 if rel.endswith(".sh") else None
        write(repo / rel, data, mode)
    git(repo, "add", "-A")
    git(repo, "commit", "-q", "-m", message)
    return git(repo, "rev-parse", "HEAD")


def make_plain_repo(repo: Path, files: Mapping[str, bytes]) -> str:
    """只含給定檔案的暫存 git repo（單一 commit）；回傳 HEAD。"""
    repo = Path(repo)
    repo.mkdir(parents=True, exist_ok=True)
    git(repo, "init", "-q", "-b", "main")
    return commit_files(repo, files, "init")


# ---------------------------------------------------------------- Python bundle 內容


STUB_INTERPRETER = "#!/bin/sh\n# 測試用假直譯器（不得被執行）\nexit 97\n".encode("utf-8")


def shim_interpreter(log: Path) -> bytes:
    """把 ``$0``、argv、cwd 附加寫入紀錄檔後，exec 主機的 python3（R4-01 審查者的反例）。"""
    host = os.path.realpath(getattr(sys, "_base_executable", sys.executable))
    return (
        "#!/bin/sh\n"
        f"printf '%s|%s|%s\\n' \"$0\" \"$*\" \"$PWD\" >> {shlex.quote(str(log))}\n"
        f"exec {shlex.quote(host)} \"$@\"\n"
    ).encode("utf-8")


def _record_hash(data: bytes) -> str:
    return base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode("ascii")


def write_pyyaml_record(site: Path, dist: str = f"pyyaml-{PYYAML_VERSION}.dist-info") -> None:
    """依 site 內實際的 ``yaml/`` 與 dist-info 重寫 ``RECORD``（pyc 項目不帶雜湊；另含一個 A 包沒有的項目）。"""
    rows: list[str] = []
    for top in ("yaml", dist):
        base = site / top
        for path in sorted(base.rglob("*"), key=lambda p: p.relative_to(site).as_posix()):
            if not path.is_file():
                continue
            rel = path.relative_to(site).as_posix()
            if rel == f"{dist}/RECORD":
                continue
            if "__pycache__" in path.parts or path.suffix == ".pyc":
                rows.append(f"{rel},,")
                continue
            data = path.read_bytes()
            rows.append(f"{rel},sha256={_record_hash(data)},{len(data)}")
    rows.append(f"_yaml/__init__.py,sha256={_record_hash(b'phantom')},1402")   # RECORD 有、但 A 包沒有（允許）
    rows.append(f"{dist}/RECORD,,")
    write(site / dist / "RECORD", "\n".join(rows) + "\n")


def _layout_content(rel: str, *, version: str) -> bytes | None:
    """v0.5.1 版面清單中非特殊檔案的合成內容（特殊檔案回傳 None，由 make_py_bundle 處理）。"""
    if rel.endswith(".pyc"):
        return b"\x00\x00\x00\x00stub-pyc " + rel.encode("utf-8")
    if rel.endswith(".so"):
        return b"\x7fELF-stub " + rel.encode("utf-8")
    if "/site-packages/pyyaml-" in rel and rel.endswith("/METADATA"):
        return f"Metadata-Version: 2.1\nName: PyYAML\nVersion: {PYYAML_VERSION}\n".encode("ascii")
    if "/site-packages/pip-" in rel and rel.endswith("/METADATA"):
        return b"Metadata-Version: 2.1\nName: pip\nVersion: 24.0\n"
    if rel.endswith("/yaml/__init__.py"):
        return f'__version__ = "{PYYAML_VERSION}"\n'.encode("ascii")
    return f"# 合成檔案 {rel}\n".encode("utf-8")


@dataclasses.dataclass
class PyBundle:
    """合成的 Stage 1 Python bundle 根（含 ``release-manifest.json``）。"""

    root: Path

    def path(self, rel: str) -> Path:
        return self.root / rel

    def manifest(self) -> dict[str, Any]:
        return read_json(self.root / "release-manifest.json")

    def write_manifest(self, manifest: Mapping[str, Any]) -> None:
        fakes._write_json(self.root / "release-manifest.json", manifest)

    def edit_manifest(self, fn: Callable[[dict[str, Any]], None], *, refresh: bool = False) -> None:
        manifest = self.manifest()
        fn(manifest)
        self.write_manifest(manifest)
        if refresh:
            self.refresh()
        else:
            fakes._write_bundle_sums(self.root)

    def write_file(self, rel: str, data: bytes | str, *, mode: int | None = None) -> Path:
        return write(self.root / rel, data, mode)

    def remove(self, rel: str) -> None:
        target = self.root / rel
        if target.is_dir() and not target.is_symlink():
            shutil.rmtree(target)
        else:
            target.unlink()

    def refresh(self, *, runtime: bool = True, trees: bool = True, fingerprint: bool = True,
                sums: bool = True) -> None:
        """依目前檔案重算 manifest 內可由檔案推得的值，使「包內 manifest 與檔案自洽」。"""
        manifest = self.manifest()
        components = manifest["components"]
        if runtime:
            components["daemon"]["runtime"]["sha256"] = sha256_file(self.root / "py/bin/python3")
        if trees:
            tree = fakes.package_tree_sha256(self.root / "py")
            components["daemon"]["package"]["tree_sha256"] = tree
            components["python_cli_delegate"]["tree_sha256"] = tree
        if fingerprint:
            components["daemon"]["code_fingerprint"] = code_fingerprint(self.root / "py" / "sw_core")
        self.write_manifest(manifest)
        if sums:
            fakes._write_bundle_sums(self.root)


def interpreter_bytes(kind: str, *, shim_log: Path | None = None) -> bytes:
    if kind == "stub":
        return STUB_INTERPRETER
    if kind == "shim":
        assert shim_log is not None
        return shim_interpreter(shim_log)
    if kind == "real":
        return Path(os.path.realpath(getattr(sys, "_base_executable", sys.executable))).read_bytes()
    raise ValueError(kind)


def make_py_bundle(
    dest: Path,
    *,
    files: Mapping[str, bytes],
    revision: str,
    contract_revision: str,
    version: str,
    target: str,
    interpreter: bytes,
    home: str,
    py_version: str,
) -> PyBundle:
    """建立 Stage 1 Python bundle 根：版面比照 v0.5.1 正式 tarball（含 pip、yaml 快取等剝除類項目）。

    ``files`` 是暫存 repo 在該 revision 的全部檔案（只取 ``sw_core/`` 與 ``serialwrapd.py``）。
    """
    dest = Path(dest)
    for rel in V051_EMPTY_DIRS:
        (dest / rel).mkdir(parents=True, exist_ok=True)
    special = {
        "bin/serialwrap", "bin/serialwrapd", "py/VERSION", "py/pyvenv.cfg", "py/serialwrapd.py",
        "py/bin/python", "py/bin/python3", "py/bin/python3.12", f"{SITE}/VERSION",
    }
    for raw in V051_FILES:
        # 版面清單取自 python3.12 的正式 tarball；site-packages 目錄名依本機直譯器的主次版號。
        rel = raw.replace("py/lib/python3.12/", f"py/lib/{PY_MM}/")
        if rel in special:
            continue
        if re.search(r"/(pyyaml-[^/]+\.dist-info)/RECORD$", rel):
            continue
        mode = 0o755 if rel.startswith("py/bin/pip") else None
        write(dest / rel, _layout_content(rel, version=version) or b"", mode)
    for name in ("python", "python3", "python3.12"):
        write(dest / "py" / "bin" / name, interpreter, 0o755)
    write(dest / "bin/serialwrap", "#!/bin/sh\n# Stage 1 CLI（將被候選 B 的位元組取代）\n", 0o755)
    write(dest / "bin/serialwrapd", "#!/bin/sh\n# Stage 1 launcher（將被候選 B 的位元組取代）\n", 0o755)
    write(dest / "py/VERSION", f"{version}\n")
    write(dest / SITE / "VERSION", f"{version}\n")
    write(dest / "THIRD-PARTY-LICENSES.txt", "第三方授權清單（v053 起的安裝包才有）\n")
    write(dest / "py/serialwrapd.py", files["serialwrapd.py"])
    write(dest / "py/pyvenv.cfg", (
        f"home = {home}\n"
        "include-system-site-packages = false\n"
        f"version = {py_version}\n"
        f"executable = {home}/python3\n"
        f"command = {home}/python3 -m venv --copies {dest / 'py'}\n"))
    for rel, data in files.items():
        if rel.startswith("sw_core/"):
            write(dest / "py" / rel, data)
            write(dest / SITE / rel, data)
    write_pyyaml_record(dest / SITE)

    package_tree = fakes.package_tree_sha256(dest / "py")
    assets_dir = dest / "py" / "sw_core" / "assets"
    manifest = {
        "schema_version": 1,
        "bundle_version": version,
        "stage": "1A",
        "created_at": "2026-12-01T00:00:00Z",
        "target": target,
        "git_revision": revision,
        "contract_revision": contract_revision,
        "components": {
            "cli": {"implementation": "rust", "version": version, "git_revision": revision,
                    "path": "bin/serialwrap", "sha256": sha256_file(dest / "bin/serialwrap")},
            "python_cli_delegate": {
                "entry": ["py/bin/python3", "-I", "-B", "-m", "sw_core.cli"],
                "tree_sha256": package_tree,
                "runtime_python_version": py_version,
            },
            "daemon": {
                "implementation": "python",
                "version": version,
                "git_revision": revision,
                "entry": ["py/bin/python3", "-I", "-B", "py/serialwrapd.py"],
                "state_schema": "python-state-v0",
                "code_fingerprint": code_fingerprint(dest / "py" / "sw_core"),
                "launcher": {"path": "bin/serialwrapd", "sha256": sha256_file(dest / "bin/serialwrapd")},
                "runtime": {"path": "py/bin/python3", "python_version": py_version,
                            "sha256": sha256_file(dest / "py/bin/python3")},
                "package": {"name": "serialwrap", "version": version, "wheel_sha256": None,
                            "tree_sha256": package_tree},
            },
            "assets": {
                "skill_sha256": sha256_file(assets_dir / "skill" / "SKILL.md"),
                "skill_windows_sha256": sha256_file(assets_dir / "skill" / "SKILL_WINDOWS.md"),
                "profiles_sha256": fakes.tree_sha256(assets_dir / "profiles"),
            },
            "supervisor": {
                "default_mode": "on-demand",
                "definition_sha256": sha256_file(dest / "py" / "sw_core" / "systemd_units.py"),
                "task_xml_template_sha256": fakes._task_xml_template_sha256(),
            },
        },
        "pairing": {"rule": "exact", "cli_version": version, "daemon_version": version},
    }
    bundle = PyBundle(dest)
    bundle.write_manifest(manifest)
    fakes._write_bundle_sums(dest)
    return bundle


# ---------------------------------------------------------------- 候選 B


def make_candidate(root: Path, *, version: str, stage: str, revision: str, py_manifest: Mapping[str, Any]) -> Path:
    """以 ``make_bundle`` 合成候選 B，並把 revision 與共同欄位對齊同源的 Python bundle manifest。

    ``stage``：``"3"``（退役形狀）、``"rust-2"``／``"rust-2-dev"``（Stage 2 形狀）、``"1A"``／``"ab-pair"``
    （daemon 為 python，builder 應拒收）。
    """
    daemon_impl = "python" if stage in {"1A", "ab-pair"} else "rust"
    bundle = fakes.make_bundle(Path(root), version=version, stage=stage, daemon_impl=daemon_impl,
                               target=py_manifest["target"])
    manifest = read_json(bundle / "release-manifest.json")
    manifest["git_revision"] = revision
    manifest["components"]["cli"]["git_revision"] = revision
    manifest["components"]["daemon"]["git_revision"] = revision
    manifest["contract_revision"] = py_manifest["contract_revision"]
    manifest["target"] = py_manifest["target"]
    manifest["components"]["assets"] = copy.deepcopy(py_manifest["components"]["assets"])
    manifest["components"]["supervisor"] = copy.deepcopy(py_manifest["components"]["supervisor"])
    fakes._write_json(bundle / "release-manifest.json", manifest)
    fakes._write_bundle_sums(bundle)
    return bundle


def rewrite_manifest(bundle: Path, fn: Callable[[dict[str, Any]], None]) -> None:
    manifest = read_json(Path(bundle) / "release-manifest.json")
    fn(manifest)
    fakes._write_json(Path(bundle) / "release-manifest.json", manifest)
    fakes._write_bundle_sums(Path(bundle))


# ---------------------------------------------------------------- World


@dataclasses.dataclass
class World:
    """一組完整的 builder 輸入：暫存 repo、候選 B、Python bundle 與（尚不存在的）輸出目錄。"""

    root: Path
    repo: Path
    head: str
    base_commit: str
    version: str
    candidate: Path
    py: PyBundle
    out: Path
    stdlib_dir: Path | None
    calls_log: Path
    shim_log: Path
    files_head: dict[str, bytes]
    files_base: dict[str, bytes]
    interpreter: str
    contract_revision: str
    home: str

    def make_py(self, dest: Path, *, files: Mapping[str, bytes] | None = None, revision: str | None = None,
                version: str | None = None) -> PyBundle:
        """以與本 world 相同的直譯器設定另建一個自洽的 Python bundle（預設內容取自 HEAD）。"""
        return make_py_bundle(
            Path(dest), files=files or self.files_head, revision=revision or self.head,
            contract_revision=self.contract_revision, version=version or self.version,
            target="x86_64-unknown-linux-gnu",
            interpreter=interpreter_bytes(self.interpreter, shim_log=self.shim_log),
            home=self.home, py_version=HOST_VERSION)

    @property
    def py_bundle(self) -> Path:
        return self.py.root

    def argv(self, *, mode: str = "py-bundle", out: Path | None = None, base_tag: str | None = None,
             candidate: Path | None = None, repo: Path | None = None, py_bundle: Path | None = None) -> list[str]:
        args = ["--candidate", str(candidate or self.candidate), "--repo", str(repo or self.repo),
                "--out", str(out or self.out)]
        if mode == "py-bundle":
            args += ["--py-bundle", str(py_bundle or self.py_bundle)]
        elif mode != "mkbundle":
            raise ValueError(mode)
        if base_tag is not None:
            args += ["--base-tag", base_tag]
        return args

    def mkbundle_calls(self) -> list[str]:
        if not self.calls_log.exists():
            return []
        return [line for line in self.calls_log.read_text(encoding="utf-8").splitlines() if line]

    def candidate_manifest(self) -> dict[str, Any]:
        return read_json(self.candidate / "release-manifest.json")

    def rewrite_candidate(self, fn: Callable[[dict[str, Any]], None]) -> None:
        rewrite_manifest(self.candidate, fn)

    def fake_stdlib(self, files: Mapping[str, str] | None = None) -> Path:
        assert self.stdlib_dir is not None, "此 world 使用真實標準函式庫"
        for rel, text in (files or {}).items():
            write(self.stdlib_dir / rel, text)
        return self.stdlib_dir


def make_world(
    root: Path,
    *,
    version: str = "0.5.1",
    candidate_stage: str = "3",
    interpreter: str = "stub",
    meta_python_version: str | None = None,
    mkbundle_mode: str = "ok",
) -> World:
    """建立 builder 的全部輸入並自檢（schema、git revision、Python bundle 的樹雜湊），再回傳。

    ``interpreter``：``stub``（幾個位元組的假直譯器，``home`` 指向暫存的假標準函式庫）、``real``（主機直譯器的
    複本，``home`` 指向真實的 base，可實際 ``-I -B`` 匯入）、``shim``（記錄呼叫後 exec 主機 python3）。
    """
    root = Path(root)
    root.mkdir(parents=True, exist_ok=True)
    repo = root / "repo"
    pybundle_root = root / "pybundle"
    calls_log = root / "mkbundle-calls.log"
    shim_log = root / "shim.log"
    py_version = HOST_VERSION
    stub = mkbundle_stub(prebuilt=pybundle_root, calls_log=calls_log, mode=mkbundle_mode)
    meta = meta_python_version or py_version

    files_base = repo_files(meta_version=meta, stub=stub, head=False)
    files_head = repo_files(meta_version=meta, stub=stub, head=True)
    repo.mkdir(parents=True)
    git(repo, "init", "-q", "-b", "main")
    base_commit = commit_files(repo, files_base, "base v0.4.1")
    git(repo, "tag", BASE_TAG)
    head = commit_files(repo, {k: v for k, v in files_head.items() if files_base.get(k) != v}, "head")
    contract_revision = git(repo, "rev-parse", "HEAD:contracts")
    assert git(repo, "status", "--porcelain", "--untracked-files=all") == ""

    stdlib_dir: Path | None = None
    if interpreter == "real":
        home = os.path.dirname(os.path.realpath(getattr(sys, "_base_executable", sys.executable)))
    else:
        prefix = root / "hostpy"
        (prefix / "bin").mkdir(parents=True, exist_ok=True)
        stdlib_dir = prefix / "lib" / PY_MM
        write(stdlib_dir / "os.py", "# 假標準函式庫\n")
        write(stdlib_dir / "sub" / "mod.py", "X = 1\n")
        home = str(prefix / "bin")

    py = make_py_bundle(
        pybundle_root, files=files_head, revision=head, contract_revision=contract_revision, version=version,
        target="x86_64-unknown-linux-gnu", interpreter=interpreter_bytes(interpreter, shim_log=shim_log),
        home=home, py_version=py_version)
    candidate = make_candidate(root / "candidate", version=version, stage=candidate_stage, revision=head,
                               py_manifest=py.manifest())
    world = World(root=root, repo=repo, head=head, base_commit=base_commit, version=version, candidate=candidate,
                  py=py, out=root / "out", stdlib_dir=stdlib_dir, calls_log=calls_log, shim_log=shim_log,
                  files_head=files_head, files_base=files_base, interpreter=interpreter,
                  contract_revision=contract_revision, home=home)
    selfcheck_world(world)
    return world


def selfcheck_world(world: World) -> None:
    """fixture 自洽檢查：失敗時是 fixture 的缺陷，不是被測功能不存在。"""
    import jsonschema

    from tools.stage3 import ab_manifest

    schema = read_json(REPO_ROOT / "contracts" / "release_manifest.schema.json")
    validator = jsonschema.validators.validator_for(schema)(schema)
    manifests = [("py-bundle", world.py_bundle)]
    if world.candidate_manifest().get("stage") != "3":      # 退役形狀的 schema 要等 T16；make_bundle 的 stage 3 形狀不通過現行 schema
        manifests.append(("candidate", world.candidate))
    for label, root in manifests:
        errors = [e.message for e in validator.iter_errors(read_json(root / "release-manifest.json"))]
        assert not errors, f"fixture 缺陷：{label} manifest 不符 schema：{errors}"
    py_manifest = world.py.manifest()
    problems = ab_manifest.verify_bundle(world.py_bundle, py_manifest, label="A")
    assert problems == [], f"fixture 缺陷：Python bundle 的樹雜湊或元件雜湊不自洽：{problems}"
    assert py_manifest["git_revision"] == world.head == git(world.repo, "rev-parse", "HEAD")
    assert world.candidate_manifest()["git_revision"] == world.head
    assert git(world.repo, "status", "--porcelain", "--untracked-files=all") == ""
    assert not world.out.exists()
    assert (world.candidate / "bin/serialwrap").read_bytes() != (world.py_bundle / "bin/serialwrap").read_bytes()


# ---------------------------------------------------------------- builder 載入與執行


@dataclasses.dataclass
class Run:
    rc: int
    stdout: str
    stderr: str
    last: dict[str, Any] | None


def builder() -> Any:
    """載入 ``scripts/rust/mk_ab_pair.py``（函式內延遲載入；檔案不存在時由 import 機制自然失敗）。"""
    existing = sys.modules.get("mk_ab_pair")
    if existing is not None:
        return existing
    spec = importlib.util.spec_from_file_location("mk_ab_pair", BUILDER_PATH)
    if spec is None or spec.loader is None:
        raise ImportError(f"cannot load {BUILDER_PATH.name}")
    module = importlib.util.module_from_spec(spec)
    sys.modules["mk_ab_pair"] = module
    try:
        spec.loader.exec_module(module)
    except BaseException:
        sys.modules.pop("mk_ab_pair", None)
        raise
    return module


@contextlib.contextmanager
def deadline(seconds: int = 180) -> Iterator[None]:
    """builder 卡住（例如讀取 FIFO）時以逾時中止，避免整個 pytest 行程掛住。"""
    if not hasattr(signal, "SIGALRM"):
        yield
        return

    def _expired(signum: int, frame: Any) -> None:
        raise TimeoutError("builder 逾時：可能卡在讀取特殊檔案")

    previous = signal.signal(signal.SIGALRM, _expired)
    signal.alarm(seconds)
    try:
        yield
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, previous)


def _last_json(text: str) -> dict[str, Any] | None:
    lines = [line for line in text.splitlines() if line.strip()]
    if not lines:
        return None
    try:
        value = json.loads(lines[-1])
    except ValueError:
        return None
    return value if isinstance(value, dict) else None


def _call_main(argv: Sequence[str]) -> int:
    module = builder()
    try:
        with deadline():
            code = module.main(list(argv))
    except SystemExit as exc:
        code = exc.code
    if code is None:
        return 0
    assert isinstance(code, int), f"main 必須回傳整數結束碼，得到 {code!r}"
    return code


def run_builder(argv: Sequence[str], capfd: Any) -> Run:
    """同行程呼叫 ``main(argv)``，以 ``capfd`` 取得 stdout／stderr（含檔案描述子層級的輸出）。"""
    capfd.readouterr()
    rc = _call_main(argv)
    captured = capfd.readouterr()
    return Run(rc, captured.out, captured.err, _last_json(captured.out))


def quiet_run(argv: Sequence[str]) -> Run:
    """不依賴 pytest fixture 的同行程呼叫（供模組層 memoize 的乾淨基線使用）。"""
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = _call_main(argv)
    return Run(rc, out.getvalue(), err.getvalue(), _last_json(out.getvalue()))


_BASELINES: set[str] = set()


def assert_clean_ok(factory: Any, *, mode: str = "py-bundle", **world_kwargs: Any) -> None:
    """同一 fixture 的乾淨版本必須 exit 0（每個拒收類測試先確認，避免 exit 非零來自 fixture 缺陷）。"""
    key = repr((mode, sorted(world_kwargs.items())))
    if key in _BASELINES:
        return
    root = factory.mktemp("clean-baseline")
    world = make_world(root, **world_kwargs)
    run = quiet_run(world.argv(mode=mode))
    assert run.rc == 0, f"乾淨基線不是 exit 0：rc={run.rc} stderr={run.stderr[-400:]!r}"
    assert world.out.is_dir()
    _BASELINES.add(key)


def build_ok(world: World, capfd: Any, *, mode: str = "py-bundle", out: Path | None = None) -> Run:
    run = run_builder(world.argv(mode=mode, out=out), capfd)
    assert run.rc == 0, f"builder 失敗：rc={run.rc} stderr={run.stderr[-600:]!r}"
    assert run.last is not None and run.last.get("ok") is True, run.stdout
    assert Path(out or world.out).is_dir()
    return run


# ---------------------------------------------------------------- 讀回 A 包內容


def manifest_of(out: Path) -> dict[str, Any]:
    return read_json(Path(out) / "release-manifest.json")


def pair_json(out: Path) -> dict[str, Any]:
    return read_json(Path(out) / "ab-pair.json")


def tree_json(out: Path) -> Any:
    return read_json(Path(out) / "ab-pair-tree.json")


def find_rows(doc: Any, required: set[str]) -> list[dict[str, Any]]:
    """在 JSON 文件的頂層找出「元素全是含 ``required`` 鍵的 dict」的清單（設計未寫死外層鍵名）；須恰有一個。"""
    values = [doc] if isinstance(doc, list) else list(doc.values())
    found = [v for v in values if isinstance(v, list) and v
             and all(isinstance(x, dict) and required <= set(x) for x in v)]
    assert len(found) == 1, f"應恰有一個項目清單（鍵 {sorted(required)}），找到 {len(found)} 個"
    return found[0]


def tree_entries(tree: Any) -> list[dict[str, Any]]:
    """``ab-pair-tree.json`` 的檔案項目清單：每列含 path／size／sha256／class（外層鍵名設計未定）。"""
    return find_rows(tree, {"path", "size", "sha256", "class"})


def string_values(doc: Any) -> set[str]:
    """遞迴取出 JSON 文件內所有字串值。"""
    if isinstance(doc, str):
        return {doc}
    if isinstance(doc, dict):
        return set().union(*(string_values(v) for v in doc.values())) if doc else set()
    if isinstance(doc, list):
        return set().union(*(string_values(v) for v in doc)) if doc else set()
    return set()


def tree_metadata_field(tree: Any) -> list[str]:
    """找出「恰為四個元資料檔名」的欄位值（欄位名設計未定）。"""
    if not isinstance(tree, dict):
        raise AssertionError("ab-pair-tree.json 應為 JSON 物件（含元資料檔名欄位）")
    found = [v for v in tree.values()
             if isinstance(v, list) and v and all(isinstance(x, str) for x in v)
             and sorted(v) == sorted(METADATA_FILES)]
    assert len(found) == 1, "ab-pair-tree.json 應有恰一個欄位列出四個元資料檔名"
    return found[0]


def out_files(out: Path) -> list[str]:
    root = Path(out)
    return sorted(p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file() or p.is_symlink())


def expected_sums(out: Path) -> str:
    """P-5：依實際檔案重算；只豁免根目錄的 release-manifest.json 與 SHA256SUMS。"""
    return fakes._expected_bundle_sums(Path(out))


# ---------------------------------------------------------------- 共用驗證函式（V-1～V-6）


def verify_pair(bundle: Path, anchor: str) -> Any:
    """呼叫 ``tools.stage3.ab_pair_tree.verify_pair_bundle``；回傳物件須有 ``ok`` 與 ``step``（停在哪一步）。"""
    module = importlib.import_module("tools.stage3.ab_pair_tree")
    return module.verify_pair_bundle(Path(bundle), anchor_sha256=anchor)


# ---------------------------------------------------------------- 雜湊鏈竄改


def _replace_once(path: Path, old: str, new: str) -> None:
    text = Path(path).read_text(encoding="utf-8")
    assert text.count(old) == 1, f"{Path(path).name} 內應恰有一處 {old[:12]}…，實際 {text.count(old)} 處"
    Path(path).write_text(text.replace(old, new), encoding="utf-8")


def flip_payload_and_rewrite(bundle: Path, rel: str, *, through: str) -> None:
    """改一個酬載檔（大小不變），並把被改那層以下的雜湊逐層一致地改寫到 ``through`` 為止。

    ``through``：``payload``（只改檔案）→ ``tree``（再改 ab-pair-tree.json）→ ``pair``（再改 ab-pair.json）→
    ``manifest``（再改 release-manifest.json；錨點仍是原值）。不重寫 SHA256SUMS。
    """
    bundle = Path(bundle)
    target = bundle / rel
    old = sha256_file(target)
    data = bytearray(target.read_bytes())
    data[len(data) // 2] ^= 0x01
    target.write_bytes(bytes(data))
    new = sha256_file(target)
    assert old != new
    if through == "payload":
        return
    tree = bundle / "ab-pair-tree.json"
    old_tree = sha256_file(tree)
    _replace_once(tree, old, new)
    new_tree = sha256_file(tree)
    if through == "tree":
        return
    pair = bundle / "ab-pair.json"
    old_pair = sha256_file(pair)
    _replace_once(pair, old_tree, new_tree)
    new_pair = sha256_file(pair)
    if through == "pair":
        return
    _replace_once(bundle / "release-manifest.json", old_pair, new_pair)
    assert through == "manifest"


def refresh_sums(bundle: Path) -> None:
    fakes._write_bundle_sums(Path(bundle))


# ---------------------------------------------------------------- 注入：複製後改寫、開檔攔截


def after_copy_hook(monkeypatch: Any, basename: str, action: Callable[[Path], None]) -> list[Path]:
    """builder 以 ``shutil.copy``／``copy2``／``copyfile`` 複製出名為 ``basename`` 的檔案後，對目的檔執行 ``action``。

    ``action`` 必須是冪等的（``copy2`` 內部會再呼叫 ``copyfile``）。回傳「已觸發的目的檔」清單，測試須斷言它非空
    （證明注入確實發生；若 builder 不用這三個函式複製，測試會明確失敗而不是假綠）。
    """
    fired: list[Path] = []

    def wrap(original: Callable[..., Any]) -> Callable[..., Any]:
        def inner(src: Any, dst: Any, *args: Any, **kwargs: Any) -> Any:
            result = original(src, dst, *args, **kwargs)
            target = Path(dst)
            if target.is_dir():
                target = target / Path(src).name
            if target.name == basename:
                action(target)
                fired.append(target)
            return result
        return inner

    for name in ("copy", "copy2", "copyfile"):
        monkeypatch.setattr(shutil, name, wrap(getattr(shutil, name)))
    return fired


def corrupt_last_byte(path: Path) -> None:
    data = Path(path).read_bytes()
    Path(path).write_bytes(data[:-1] + b"X")


def plant_leaked_pyc(path: Path) -> None:
    write(Path(path).parent / "__pycache__" / f"leak.{sys.implementation.cache_tag}.pyc", b"\x00\x00\x00\x00leak")


def is_cache_path(value: Any) -> bool:
    if isinstance(value, int):
        return False
    text = os.fsdecode(os.fspath(value))
    return "__pycache__" in Path(text).parts or text.endswith(".pyc")


def intercept_opens(monkeypatch: Any, decide: Callable[[str], BaseException | None]) -> dict[str, Any]:
    """攔截 ``builtins.open``、``io.open``、``os.open``：``decide(path)`` 回傳例外就丟出，否則照常。

    回傳 ``{"seen": [...]}``：攔截器看過的全部路徑（供「正控」斷言：攔截確實生效）。
    """
    import builtins

    state: dict[str, Any] = {"seen": []}

    def wrap(original: Callable[..., Any]) -> Callable[..., Any]:
        def inner(path: Any, *args: Any, **kwargs: Any) -> Any:
            if not isinstance(path, int):
                text = os.fsdecode(os.fspath(path))
                state["seen"].append(text)
                exc = decide(text)
                if exc is not None:
                    raise exc
            return original(path, *args, **kwargs)
        return inner

    monkeypatch.setattr(builtins, "open", wrap(builtins.open))
    monkeypatch.setattr(io, "open", wrap(io.open))
    monkeypatch.setattr(os, "open", wrap(os.open))
    return state


# ---------------------------------------------------------------- 位元組碼快取與直譯器


def make_stale_pyc(py_file: Path) -> Path:
    """為 ``py_file`` 放一個有效的 ``.pyc``：由另一版來源編譯，標頭 mtime 與大小都符合現行 ``.py``，
    讓 ``marker()`` 回傳 ``STALE``。"""
    py_file = Path(py_file)
    real = py_file.stat()
    alt = py_file.with_name(py_file.stem + "_alt_src.txt")
    body = 'def marker():\n    return "STALE"\n'
    padding = real.st_size - len(body.encode("utf-8"))
    assert padding >= 0, "替身來源太短，無法補到與現行 .py 相同大小"
    alt.write_text(body + "#" * (padding - 1) + ("\n" if padding else ""), encoding="utf-8")
    assert alt.stat().st_size == real.st_size
    os.utime(alt, ns=(real.st_atime_ns, real.st_mtime_ns))
    cache = py_file.parent / "__pycache__" / f"{py_file.stem}.{sys.implementation.cache_tag}.pyc"
    cache.parent.mkdir(parents=True, exist_ok=True)
    # 以 .py 的路徑名稱編譯，但內容取自 alt；timestamp 式 pyc 的標頭記錄的是 alt 的 mtime／大小。
    py_compile.compile(str(alt), cfile=str(cache), dfile=str(py_file), doraise=True,
                       invalidation_mode=py_compile.PycInvalidationMode.TIMESTAMP)
    alt.unlink()
    return cache


def make_sourceless_pyc(dest: Path, source: str = "VALUE = 'SOURCELESS'\n") -> Path:
    """寫一個沒有對應 ``.py`` 的 sourceless ``.pyc``（直譯器會以 sourceless 方式匯入）。"""
    dest = Path(dest)
    dest.parent.mkdir(parents=True, exist_ok=True)
    scratch = dest.parent / ("_scratch_" + dest.stem + ".txt")
    scratch.write_text(source, encoding="utf-8")
    py_compile.compile(str(scratch), cfile=str(dest), doraise=True)
    scratch.unlink()
    return dest


def run_pack_python(python: Path, code: str, *, timeout: int = 60) -> subprocess.CompletedProcess:
    """以該直譯器 ``-I -B -c`` 執行（venv 的 ``pyvenv.cfg`` 讓它找到自己的 site-packages）。"""
    return subprocess.run([str(python), "-I", "-B", "-c", code], capture_output=True, text=True,
                          encoding="utf-8", timeout=timeout, cwd="/")


# ---------------------------------------------------------------- A/B manifest 嫁接


def graft_pair(repo: Path, world: World, pack: Path, anchor: str) -> Path:
    """把 builder 產出的 A 包與候選 B 嫁接進 ``fakes_suites.l15_manifest`` 建立的 A/B manifest repo。

    ``anchor`` 必須是 builder stdout 最後一行的 ``manifest_sha256``（錨點來源規則：不得從磁碟重算）。
    只替換 ``bundles/A``、``bundles/B``，並更新依賴它們的凍結雜湊（兩側 release manifest、run context）。
    回傳 ``ab-manifest.json`` 路徑；呼叫端自行 ``ab_manifest.load_manifest``。
    """
    repo = Path(repo)
    bundles = repo / "bundles"
    shutil.rmtree(bundles / "A")
    shutil.rmtree(bundles / "B")
    shutil.copytree(world.candidate, bundles / "B", symlinks=True)
    shutil.copytree(pack, bundles / "A", symlinks=True)
    manifest_path = repo / "ab-manifest.json"
    doc = read_json(manifest_path)
    for side in doc["sides"]:
        label = side["label"]
        if label == "A":
            side["release_manifest"]["sha256"] = anchor
        else:
            side["release_manifest"]["sha256"] = sha256_file(bundles / "B" / "release-manifest.json")
    context_path = repo / doc["candidate_context"]["path"]
    context = read_json(context_path)
    context["archive_sha256"] = sha256_file(fakes.rc_archive(bundles / "B"))
    context["artifact_id"] = sha256_file(bundles / "B" / "release-manifest.json")
    fakes._write_json(context_path, context)
    doc["candidate_context"]["sha256"] = sha256_file(context_path)
    fakes._write_json(manifest_path, doc)
    return manifest_path


def rewrite_pair_chain_consistently(bundle: Path, rel: str = "py/serialwrapd.py") -> None:
    """A/B manifest 載入後、adapter 驗證前，整條鏈被一致地改寫（payload→tree→pair→manifest）。"""
    flip_payload_and_rewrite(bundle, rel, through="manifest")
    refresh_sums(bundle)


# ---------------------------------------------------------------- slice21 身分檢查：合成的 /proc 根


@dataclasses.dataclass
class IdentityScene:
    """P-11 的測試場景：以合成 Python bundle 當「A 包」，另建假 ``/proc/<pid>/{exe,cmdline}``。"""

    root: Path
    world: World
    proc_root: Path
    pid: int = 4242

    @property
    def bundle(self) -> Path:
        return self.world.py_bundle

    @property
    def manifest_path(self) -> Path:
        return self.bundle / "release-manifest.json"

    @property
    def interpreter(self) -> Path:
        return self.bundle / "py" / "bin" / "python3"

    @property
    def script(self) -> Path:
        return self.bundle / "py" / "serialwrapd.py"

    @property
    def prefix(self) -> list[str]:
        return [str(self.bundle / "bin" / "serialwrapd")]

    def accept_cmdline(self) -> list[str]:
        return [str(self.interpreter), "-I", "-B", str(self.script)]

    def write_proc(self, *, exe: Path, cmdline: Sequence[str]) -> None:
        proc_dir = self.proc_root / str(self.pid)
        proc_dir.mkdir(parents=True, exist_ok=True)
        add_symlink(proc_dir / "exe", exe)
        (proc_dir / "cmdline").write_bytes(b"\0".join(arg.encode("utf-8") for arg in cmdline) + b"\0")

    def accept(self) -> None:
        self.write_proc(exe=self.interpreter, cmdline=self.accept_cmdline())


def make_identity_scene(root: Path) -> IdentityScene:
    root = Path(root)
    scene = IdentityScene(root=root, world=make_world(root / "w"), proc_root=root / "proc")
    scene.accept()
    return scene


def make_fifo(path: Path) -> Path:
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    os.mkfifo(path)
    return path


def add_symlink(path: Path, target: str | Path) -> Path:
    """在 ``path`` 建立指向 ``target`` 的 symlink（已存在則先移除）。"""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.is_symlink() or path.exists():
        path.unlink()
    os.symlink(str(target), path)
    return path


def mutate_text(path: Path, old: str, new: str) -> None:
    text = Path(path).read_text(encoding="utf-8")
    assert old in text, f"{Path(path).name} 內找不到 {old!r}"
    Path(path).write_text(text.replace(old, new, 1), encoding="utf-8")


def noop(*_: Any, **__: Any) -> None:
    return None


__all__ = [name for name in dir() if not name.startswith("_")]
