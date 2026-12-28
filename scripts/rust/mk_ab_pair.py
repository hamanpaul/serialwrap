#!/usr/bin/env python3
"""同 CLI 的 A 配對包 builder（Stage 3 N2；design-newwork §5）。

Stage 3 L1.5 A/B 的 A 側是「同一份 Rust CLI＋repo 凍結的 Python daemon（sw_core）」的配對包（擁有者 12-11 裁決 B4 (b)）。
本工具從候選 B（Stage 2 或 Stage 3 的 Rust bundle）取 CLI 與 launcher 的位元組，從同一 revision 的 repo 取 Python
部分（以既有 ``mkbundle.sh --stage 1`` 產生，或經 ``--py-bundle`` 傳入已建好的 Stage 1 bundle 根），逐檔移植成 A 包，
並寫入單向雜湊鏈（``ab-pair-tree.json`` → ``ab-pair.json`` → ``release-manifest.json``，P-15）。

用法::

    python3 scripts/rust/mk_ab_pair.py --candidate <B bundle 根> --repo <checkout> --out <A 包輸出目錄> \\
        [--py-bundle <Stage 1 bundle 根>] [--base-tag v0.4.1]

結束碼：0 成功；2 輸入不合法（P-1、P-13）；3 配對不成立（P-2、P-8）；4 環境不合（P-7）；5 來源或部署樹不符
（P-14、P-15）；6 mkbundle 以非零結束（不產生 ``--out``）；1 內部錯誤。除 stdout 最後一行的 JSON 外，不輸出例外字串。

信任邊界（design §5.0）：建包主機、``--repo`` 與本工具所在 checkout 的信任程度比照發布建置；受核對的輸入是候選 B 與
Python bundle。本工具不在輸入樹上啟動任何行程（git 除外；mkbundle 路徑只多 mkbundle 本身），也不匯入任何受檢樹的模組。
``mkbundle.sh`` 與 ``crates/**`` 不屬本工具範圍，本工具只呼叫既有的 ``--stage 1``，絕不跑 cargo 產生 A 的 CLI。
"""
from __future__ import annotations

import argparse
import base64
import csv
import hashlib
import io
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Sequence

ROOT = Path(__file__).resolve().parents[2]
# 與 scripts/rust/ 其他工具相同：腳本模式的 sys.path[0] 是 scripts/rust，須補 builder 所在 repo 根（不從 --repo 匯入）。
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.stage3 import ab_pair_tree, jsonio  # noqa: E402
from tools.stage3.safe_text import exception_label  # noqa: E402

EXIT_OK = 0
EXIT_INTERNAL = 1
EXIT_INPUT = 2
EXIT_PAIRING = 3
EXIT_ENV = 4
EXIT_SOURCE = 5
EXIT_MKBUNDLE = 6

CANDIDATE_STAGES = frozenset({"rust-2", "rust-2-dev", "3"})
PYYAML_VERSION = "6.0.3"                      # 發布流程的釘版（.github/workflows/release.yml）
DEFAULT_BASE_TAG = "v0.4.1"
EXPECTED_DAEMON_ENTRY = ["py/bin/python3", "-I", "-B", "py/serialwrapd.py"]
EXPECTED_DELEGATE_ENTRY = ["py/bin/python3", "-I", "-B", "-m", "sw_core.cli"]
PYVENV_KEYS = frozenset({"home", "include-system-site-packages", "version", "executable", "command"})
DIFF_SCHEMA = "stage3-ab-pair-sw-core-diff.v1"
PATCH_NAME = "ab-pair-sw-core.patch"
DIFF_NAME = "ab-pair-sw-core-diff.json"
_HEX40 = re.compile(r"[0-9a-f]{40}")
_HEX64 = re.compile(r"[0-9a-f]{64}")
_TAG = re.compile(r"[A-Za-z0-9][A-Za-z0-9._/-]*")
_SITE_RE = re.compile(r"py/lib/python\d+\.\d+/site-packages")
_RE2_NAME = re.compile(r"_?re2(?:\.py|\..*\.so|\.so)")
_RE2_DIST = re.compile(r"google[-_]re2-.*\.dist-info", re.IGNORECASE)
_PYYAML_DIST = re.compile(r"pyyaml-([^/]+)\.dist-info", re.IGNORECASE)


class PairError(Exception):
    """builder 的受控失敗：``code`` 是結束碼，``reason`` 與 ``hint`` 只放固定模板文字（不含路徑或例外訊息）。"""

    def __init__(self, code: int, reason: str, *, hint: str | None = None) -> None:
        super().__init__(reason)
        self.code = code
        self.reason = reason
        self.hint = hint


@dataclass(frozen=True)
class PairResult:
    out: Path
    manifest_sha256: str


# ---------------------------------------------------------------- 基本讀寫（先 lstat，只開啟一般檔）


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _read(path: Path, label: str, code: int) -> bytes:
    """讀一般檔；不存在、非一般檔（含 symlink、FIFO）或讀取失敗都以受控訊息中止。"""
    try:
        if not stat.S_ISREG(os.lstat(path).st_mode):
            raise PairError(code, f"{label} is not a regular file")
        with open(path, "rb") as handle:
            return handle.read()
    except OSError:
        raise PairError(code, f"cannot read {label}") from None


def _read_object(path: Path, label: str, code: int) -> tuple[bytes, dict[str, Any]]:
    data = _read(path, label, code)
    try:
        value = json.loads(data.decode("utf-8"))
    except (UnicodeError, ValueError, RecursionError):
        raise PairError(code, f"{label} is not valid JSON") from None
    if not isinstance(value, dict):
        raise PairError(code, f"{label} is not a JSON object")
    return data, value


def _write(path: Path, data: bytes) -> None:
    os.makedirs(path.parent, exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(data)


def _copy(src: Path, dst: Path) -> None:
    """逐檔複製（不用 copytree：它會開啟輸入端的快取檔）。呼叫 ``shutil.copy2``，保留模式位元。"""
    os.makedirs(dst.parent, exist_ok=True)
    shutil.copy2(src, dst)


def _json_bytes(value: Any) -> bytes:
    return jsonio.dumps_report(value).encode("utf-8")


def _get(doc: Any, *keys: str) -> Any:
    for key in keys:
        if not isinstance(doc, dict):
            return None
        doc = doc.get(key)
    return doc


def _is_hex64(value: Any) -> bool:
    return isinstance(value, str) and _HEX64.fullmatch(value) is not None


# ---------------------------------------------------------------- git（唯一會對 --repo 啟動的行程）


def _git(repo: Path, label: str, *args: str, code: int, input_data: bytes | None = None) -> bytes:
    env = dict(os.environ)
    env["GIT_OPTIONAL_LOCKS"] = "0"
    env["GIT_TERMINAL_PROMPT"] = "0"
    try:
        proc = subprocess.run(["git", "-C", str(repo), *args], capture_output=True, input=input_data, env=env,
                              check=False)
    except OSError:
        raise PairError(code, "git is unavailable") from None
    if proc.returncode != 0:
        raise PairError(code, f"git {label} failed")
    return proc.stdout


def _ls_tree(repo: Path, revision: str, path: str) -> dict[str, tuple[str, str]]:
    """``git ls-tree -r -z`` 的 ``{路徑: (mode, blob sha)}``；只允許一般檔（100644／100755）。"""
    raw = _git(repo, "ls-tree", "ls-tree", "-r", "-z", "--full-tree", revision, "--", path, code=EXIT_SOURCE)
    entries: dict[str, tuple[str, str]] = {}
    for item in raw.split(b"\0"):
        if not item:
            continue
        meta, _, name = item.partition(b"\t")
        fields = meta.decode("ascii", "replace").split(" ")
        if len(fields) != 3:
            raise PairError(EXIT_SOURCE, "git ls-tree output is malformed")
        mode, kind, sha = fields
        if kind != "blob" or mode not in ("100644", "100755"):
            raise PairError(EXIT_SOURCE, "the git tree holds a non-regular entry")
        entries[name.decode("utf-8", "surrogateescape")] = (mode, sha)
    return entries


def _cat_blobs(repo: Path, shas: Sequence[str]) -> dict[str, bytes]:
    unique = sorted(set(shas))
    if not unique:
        return {}
    raw = _git(repo, "cat-file", "cat-file", "--batch", code=EXIT_SOURCE,
               input_data=("\n".join(unique) + "\n").encode("ascii"))
    blobs: dict[str, bytes] = {}
    position = 0
    for sha in unique:
        newline = raw.find(b"\n", position)
        header = raw[position:newline].split(b" ") if newline >= 0 else []
        if len(header) != 3 or header[1] != b"blob":
            raise PairError(EXIT_SOURCE, "git cat-file output is malformed")
        size = int(header[2])
        start = newline + 1
        blobs[sha] = raw[start:start + size]
        position = start + size + 1
    return blobs


def code_fingerprint_from_git(repo: str | Path, revision: str) -> str | None:
    """P-14 第 5 項：依 ``sw_core/version.py`` 的 ``compute_code_fingerprint`` 同一演算法，從 git tree 的 blob 計算。

    只取 ``.py``、略過 ``__pycache__``、依相對路徑（字串）排序，逐檔餵入「相對路徑、``\\0``、長度、``\\0``、內容」，取
    SHA256 前 12 碼。沒有任何 ``.py`` 時回 ``None``。本函式不匯入任何受檢樹的模組；演算法一致由對照測試釘住。
    """
    entries = _ls_tree(Path(repo), revision, "sw_core")
    found: list[tuple[str, str]] = []
    for path, (_, sha) in entries.items():
        rel = path[len("sw_core/"):] if path.startswith("sw_core/") else path
        parts = rel.split("/")
        if "__pycache__" in parts[:-1] or not parts[-1].endswith(".py"):
            continue
        found.append((rel, sha))
    if not found:
        return None
    found.sort()
    blobs = _cat_blobs(Path(repo), [sha for _, sha in found])
    digest = hashlib.sha256()
    for rel, sha in found:
        data = blobs[sha]
        digest.update(rel.encode("utf-8"))
        digest.update(b"\0")
        digest.update(str(len(data)).encode("ascii"))
        digest.update(b"\0")
        digest.update(data)
    return digest.hexdigest()[:12]


def _git_blob_sha(data: bytes, hex_len: int) -> str:
    digest = hashlib.sha1(usedforsecurity=False) if hex_len == 40 else hashlib.sha256()
    digest.update(b"blob %d\0" % len(data))
    digest.update(data)
    return digest.hexdigest()


# ---------------------------------------------------------------- P-1、P-13：輸入（exit 2）


def _load_candidate(candidate: Path) -> tuple[bytes, dict[str, Any]]:
    data, doc = _read_object(candidate / "release-manifest.json", "candidate manifest", EXIT_INPUT)
    revision = doc.get("git_revision")
    if not isinstance(revision, str) or _HEX40.fullmatch(revision) is None:
        raise PairError(EXIT_INPUT, "candidate git_revision is invalid")
    version = doc.get("bundle_version")
    if not isinstance(version, str) or not version:
        raise PairError(EXIT_INPUT, "candidate bundle_version is invalid")
    # P-13：N2 不產生 stage 3 或帶 retirement 的 manifest，也不產生候選 B；輸入的 B 必須是 Rust daemon 與允許的 stage。
    if _get(doc, "components", "daemon", "implementation") != "rust":
        raise PairError(EXIT_INPUT, "the candidate daemon is not rust")
    if doc.get("stage") not in CANDIDATE_STAGES:
        raise PairError(EXIT_INPUT, "the candidate stage is not rust-2, rust-2-dev or 3")
    for label, rel, declared in (
            ("cli", "bin/serialwrap", _get(doc, "components", "cli")),
            ("launcher", "bin/serialwrapd", _get(doc, "components", "daemon", "launcher"))):
        if not isinstance(declared, dict) or declared.get("path") != rel or not _is_hex64(declared.get("sha256")):
            raise PairError(EXIT_INPUT, f"candidate {label} component is invalid")
        if not stat.S_ISREG(_lstat_mode(candidate / rel)):
            raise PairError(EXIT_INPUT, f"candidate {label} file is not a regular file")
    share = _get(doc, "components", "share")
    if share is not None:
        helper = _get(doc, "components", "share", "helper")
        if (not isinstance(helper, dict) or helper.get("path") != ab_pair_tree.SHARE_HELPER
                or not _is_hex64(helper.get("sha256"))
                or not stat.S_ISREG(_lstat_mode(candidate / ab_pair_tree.SHARE_HELPER))):
            raise PairError(EXIT_INPUT, "candidate share helper component is invalid")
    return data, doc


def _lstat_mode(path: Path) -> int:
    try:
        return os.lstat(path).st_mode
    except OSError:
        return 0


def _check_repo(repo: Path, candidate_doc: dict[str, Any]) -> str:
    """P-1：checkout 的 HEAD 等於 B 的 ``git_revision``，且工作樹乾淨（未追蹤檔也算；``__pycache__`` 由 .gitignore 排除）。"""
    head = _git(repo, "rev-parse", "rev-parse", "HEAD", code=EXIT_INPUT).decode("ascii", "replace").strip()
    if head != candidate_doc["git_revision"]:
        raise PairError(EXIT_INPUT, "the checkout HEAD differs from the candidate git_revision")
    status = _git(repo, "status", "status", "--porcelain", "--untracked-files=all", code=EXIT_INPUT)
    if status.strip():
        raise PairError(EXIT_INPUT, "the checkout work tree is not clean")
    return head


def _resolve_base(repo: Path, base_tag: str) -> str:
    if _TAG.fullmatch(base_tag) is None:
        raise PairError(EXIT_INPUT, "the base tag is invalid")
    sha = _git(repo, "rev-parse", "rev-parse", "--verify", "--quiet", f"{base_tag}^{{commit}}", code=EXIT_INPUT)
    return sha.decode("ascii", "replace").strip()


# ---------------------------------------------------------------- mkbundle 路徑（exit 6）


def _run_mkbundle(repo: Path, version: str, work: Path) -> Path:
    """在 ``--repo`` 以既有 ``mkbundle.sh --stage 1`` 產生同版 Python bundle；回傳 ``<work>/versions/<version>``。"""
    script = repo / "scripts" / "rust" / "mkbundle.sh"
    argv = ["bash", str(script), "--release-bundle", "--profile", "release", "--stage", "1",
            "--version-override", version, "--out", str(work)]
    hint = f"mkbundle failed; list git-ignored files with: git -C {repo} clean -ndX"
    try:
        proc = subprocess.run(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              check=False)
    except OSError:
        raise PairError(EXIT_MKBUNDLE, "mkbundle could not be started", hint=hint) from None
    if proc.returncode != 0:
        raise PairError(EXIT_MKBUNDLE, "mkbundle exited non-zero", hint=hint)
    root = work / "versions" / version
    if not os.path.isdir(root):
        raise PairError(EXIT_MKBUNDLE, "mkbundle produced no bundle root", hint=hint)
    return root


# ---------------------------------------------------------------- 輸入 Python bundle：掃描與分類


def _is_stripped(rel: str) -> bool:
    """剝除類（不複製、不報錯）：mkbundle 的已知附帶產物。快取規則範圍內的項目在掃描時就略過。"""
    if rel.startswith(("py/bin/pip", "py/bin/activate", "py/include/")) or rel in (
            "py/bin/Activate.ps1", "py/include", "THIRD-PARTY-LICENSES.txt"):
        return True
    match = _SITE_RE.match(rel)
    if match is None or len(rel) == match.end():
        return False
    tail = rel[match.end() + 1:]
    return tail.startswith("pip/") or tail == "pip" or re.match(r"pip-[^/]+\.dist-info(/|$)", tail) is not None


def _scan_input(root: Path) -> list[str]:
    """走訪輸入 Python bundle：快取規則範圍內的項目（``__pycache__``、``*.pyc``）一律不開啟、不列舉；symlink 與特殊檔拒收。

    回傳非剝除類的一般檔相對路徑。全程只用 scandir／lstat，不啟動行程、不開啟檔案。
    """
    kept: list[str] = []
    stack: list[tuple[str, str]] = [(os.fspath(root), "")]
    while stack:
        directory, prefix = stack.pop()
        try:
            with os.scandir(directory) as iterator:
                entries = sorted(iterator, key=lambda item: item.name)
        except OSError:
            raise PairError(EXIT_SOURCE, "cannot list the python bundle") from None
        for entry in entries:
            if entry.name == "__pycache__" or entry.name.endswith(".pyc"):
                continue
            rel = prefix + entry.name
            try:
                mode = entry.stat(follow_symlinks=False).st_mode
            except OSError:
                raise PairError(EXIT_SOURCE, "cannot inspect the python bundle") from None
            if stat.S_ISDIR(mode):
                stack.append((entry.path, rel + "/"))
            elif stat.S_ISREG(mode):
                if not _is_stripped(rel):
                    kept.append(rel)
            else:
                raise PairError(EXIT_SOURCE, "the python bundle holds a symlink or a special file")
    return kept


def _check_no_re2(root: Path) -> None:
    """P-7（靜態）：site-packages 沒有頂層名稱為 re2／_re2 的模組、套件或擴充模組，也沒有 google_re2 dist-info。

    在 P-14、P-15 分類之前執行；快取規則範圍內的項目不看（它們不會被複製）。
    """
    lib = root / "py" / "lib"
    try:
        versions = sorted(name for name in os.listdir(lib) if name.startswith("python"))
    except OSError:
        raise PairError(EXIT_SOURCE, "the python bundle has no py/lib") from None
    for name in versions:
        try:
            tops = os.listdir(lib / name / "site-packages")
        except OSError:
            continue
        for top in tops:
            if top == "__pycache__" or top.endswith(".pyc"):
                continue
            if top in ("re2", "_re2") or _RE2_NAME.fullmatch(top) or _RE2_DIST.fullmatch(top):
                raise PairError(EXIT_ENV, "the python bundle venv contains google-re2")


def _parse_pyvenv(data: bytes) -> dict[str, str]:
    values: dict[str, str] = {}
    for line in data.decode("utf-8", "replace").splitlines():
        if not line.strip():
            continue
        key, separator, value = line.partition("=")
        if not separator:
            raise PairError(EXIT_SOURCE, "pyvenv.cfg is malformed")
        values[key.strip()] = value.strip()
    return values


# ---------------------------------------------------------------- P-14：來源核對（靜態，exit 5）


@dataclass
class PyInput:
    root: Path
    manifest: dict[str, Any]
    site: str                       # 例：py/lib/python3.12/site-packages
    files: list[str]                # 非剝除類的酬載檔（不含 manifest 與 SHA256SUMS、C-1）
    pyvenv: dict[str, str]
    version: str                    # Python 版本（pyvenv.cfg 的 version）


def _classify_input(root: Path, manifest: dict[str, Any]) -> PyInput:
    kept = _scan_input(root)
    pyvenv_data = _read(root / "py" / "pyvenv.cfg", "py/pyvenv.cfg", EXIT_SOURCE)
    pyvenv = _parse_pyvenv(pyvenv_data)
    version_text = pyvenv.get("version", "")
    match = re.fullmatch(r"(\d+)\.(\d+)(?:\.\d+.*)?", version_text)
    if match is None:
        raise PairError(EXIT_SOURCE, "pyvenv.cfg version is invalid")
    site = f"py/lib/python{match.group(1)}.{match.group(2)}/site-packages"
    payload: list[str] = []
    for rel in kept:
        if rel in ("release-manifest.json", "SHA256SUMS"):
            continue                # 輸入自己的 metadata 由本工具重寫，不複製
        name = rel.rsplit("/", 1)[-1]
        if name.endswith((".pth", ".pyo")) or name in ("sitecustomize.py", "usercustomize.py"):
            raise PairError(EXIT_SOURCE, "the python bundle holds a forbidden startup or cache file")
        kind = ab_pair_tree.classify(rel)
        if kind is None:
            raise PairError(EXIT_SOURCE, "the python bundle holds an unclassified file")
        if rel.startswith("py/lib/") and not rel.startswith(site + "/"):
            raise PairError(EXIT_SOURCE, "the python bundle has a site-packages directory that pyvenv.cfg does not name")
        if kind == "C-3" and rel not in ("py/VERSION", f"{site}/VERSION"):
            raise PairError(EXIT_SOURCE, "the python bundle holds a file reserved for the builder")
        if kind == "C-1":
            continue                # 由候選 B 的位元組取代
        payload.append(rel)
    return PyInput(root, manifest, site, payload, pyvenv, version_text)


def _check_source(repo: Path, head: str, candidate_doc: dict[str, Any], pyin: PyInput) -> None:
    """P-14：來源核對，任一項不符就結束碼 5。全部是靜態核對，不啟動直譯器。"""
    manifest = pyin.manifest
    # 1：三個 git_revision 都等於 B 的 git_revision，也等於 checkout 的 HEAD。
    for value in (manifest.get("git_revision"), _get(manifest, "components", "cli", "git_revision"),
                  _get(manifest, "components", "daemon", "git_revision")):
        if value != candidate_doc["git_revision"] or value != head:
            raise PairError(EXIT_SOURCE, "the python bundle was not built from the candidate revision")
    # 2：兩份 sw_core 各自與 checkout 在該 revision 的 git tree 逐檔相同（檔案集合與 git blob SHA）。
    tree = _ls_tree(repo, head, "sw_core")
    expected = {path[len("sw_core/"):]: sha for path, (_, sha) in tree.items() if path.startswith("sw_core/")}
    hex_len = len(next(iter(expected.values()), "0" * 40))
    for prefix in ("py/sw_core/", f"{pyin.site}/sw_core/"):
        actual = {rel[len(prefix):]: rel for rel in pyin.files if rel.startswith(prefix)}
        if set(actual) != set(expected):
            raise PairError(EXIT_SOURCE, "a sw_core copy differs from the git tree (file set)")
        for name, rel in actual.items():
            if _git_blob_sha(_read(pyin.root / rel, "sw_core file", EXIT_SOURCE), hex_len) != expected[name]:
                raise PairError(EXIT_SOURCE, "a sw_core copy differs from the git tree (content)")
    # 3：py/serialwrapd.py 的 git blob SHA 等於該 revision 的 serialwrapd.py。
    script = _ls_tree(repo, head, "serialwrapd.py").get("serialwrapd.py")
    if script is None or "py/serialwrapd.py" not in pyin.files:
        raise PairError(EXIT_SOURCE, "serialwrapd.py is missing")
    if _git_blob_sha(_read(pyin.root / "py" / "serialwrapd.py", "py/serialwrapd.py", EXIT_SOURCE),
                     len(script[1])) != script[1]:
        raise PairError(EXIT_SOURCE, "py/serialwrapd.py differs from the git tree")
    # 4：daemon 與 delegate 的 entry 恰為 mkbundle 寫入的值。
    if _get(manifest, "components", "daemon", "entry") != EXPECTED_DAEMON_ENTRY:
        raise PairError(EXIT_SOURCE, "the daemon entry is not the expected one")
    if _get(manifest, "components", "python_cli_delegate", "entry") != EXPECTED_DELEGATE_ENTRY:
        raise PairError(EXIT_SOURCE, "the delegate entry is not the expected one")
    # 5：指紋由本工具自 git tree 計算，不匯入任何受檢樹。
    fingerprint = code_fingerprint_from_git(repo, head)
    if fingerprint is None or fingerprint != _get(manifest, "components", "daemon", "code_fingerprint"):
        raise PairError(EXIT_SOURCE, "the daemon code_fingerprint differs from the git tree")
    # 6a：runtime 的位元組（三份直譯器都等於 manifest 的 runtime.sha256）。
    runtime = _get(manifest, "components", "daemon", "runtime")
    if not isinstance(runtime, dict) or runtime.get("path") != "py/bin/python3" or not _is_hex64(runtime.get("sha256")):
        raise PairError(EXIT_SOURCE, "the daemon runtime record is invalid")
    interpreters = [rel for rel in pyin.files if ab_pair_tree.classify(rel) == "C-5" and rel.startswith("py/bin/")]
    if "py/bin/python3" not in interpreters:
        raise PairError(EXIT_SOURCE, "py/bin/python3 is missing")
    for rel in interpreters:
        if _sha256(_read(pyin.root / rel, "interpreter", EXIT_SOURCE)) != runtime["sha256"]:
            raise PairError(EXIT_SOURCE, "an interpreter differs from the manifest runtime sha256")
    # 6b：四處版本相等（pyvenv.cfg、runtime、delegate、B revision 的 contracts/cli_help/_meta.json）。
    meta = _git(repo, "show", "show", f"{head}:contracts/cli_help/_meta.json", code=EXIT_SOURCE)
    try:
        meta_version = json.loads(meta.decode("utf-8")).get("python_version")
    except (UnicodeError, ValueError, AttributeError, RecursionError):
        raise PairError(EXIT_SOURCE, "contracts/cli_help/_meta.json is invalid") from None
    versions = {pyin.version, runtime.get("python_version"),
                _get(manifest, "components", "python_cli_delegate", "runtime_python_version"), meta_version}
    if len(versions) != 1 or not isinstance(pyin.version, str):
        raise PairError(EXIT_SOURCE, "the python versions differ (pyvenv.cfg, runtime, delegate, _meta.json)")
    # C-5 的 pyvenv.cfg：鍵恰為五個，且不含系統 site-packages。
    if set(pyin.pyvenv) != PYVENV_KEYS or pyin.pyvenv.get("include-system-site-packages") != "false":
        raise PairError(EXIT_SOURCE, "pyvenv.cfg keys or include-system-site-packages are wrong")


def _check_pyyaml(pyin: PyInput) -> list[str]:
    """C-4：PyYAML 的每個檔都要出現在該 dist-info 的 RECORD，SHA256 與大小相符；版本須等於釘版。回傳 RECORD 有、A 包沒有的項目。"""
    site = pyin.site
    dists = sorted({rel[len(site) + 1:].split("/", 1)[0] for rel in pyin.files
                    if rel.startswith(site + "/") and _PYYAML_DIST.fullmatch(rel[len(site) + 1:].split("/", 1)[0])})
    if len(dists) != 1:
        raise PairError(EXIT_SOURCE, "the python bundle must hold exactly one PyYAML dist-info")
    dist = dists[0]
    named = _PYYAML_DIST.fullmatch(dist)
    if named is None or named.group(1) != PYYAML_VERSION:
        raise PairError(EXIT_SOURCE, "the PyYAML version is not the pinned release version")
    metadata = _read(pyin.root / site / dist / "METADATA", "PyYAML METADATA", EXIT_SOURCE).decode("utf-8", "replace")
    if _header(metadata, "Version") != PYYAML_VERSION:
        raise PairError(EXIT_SOURCE, "the PyYAML METADATA version is not the pinned release version")
    record_text = _read(pyin.root / site / dist / "RECORD", "PyYAML RECORD", EXIT_SOURCE).decode("utf-8", "replace")
    rows: dict[str, tuple[str, str]] = {}
    for row in csv.reader(io.StringIO(record_text)):
        if len(row) == 3 and row[0]:
            rows[row[0]] = (row[1], row[2])
    present: set[str] = set()
    for rel in pyin.files:
        if not rel.startswith(site + "/") or ab_pair_tree.classify(rel) != "C-4":
            continue
        inner = rel[len(site) + 1:]
        if inner == f"{dist}/RECORD":
            continue
        present.add(inner)
        record = rows.get(inner)
        data = _read(pyin.root / rel, "PyYAML file", EXIT_SOURCE)
        digest = "sha256=" + base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode("ascii")
        if record is None or record[0] != digest or record[1] != str(len(data)):
            raise PairError(EXIT_SOURCE, "a PyYAML file does not match its RECORD row")
    if not any(name.startswith("yaml/") for name in present):
        raise PairError(EXIT_SOURCE, "the python bundle has no yaml package")
    return sorted(name for name in rows if name not in present and name != f"{dist}/RECORD")


def _header(text: str, name: str) -> str | None:
    for line in text.splitlines():
        if not line.strip():
            return None
        key, separator, value = line.partition(":")
        if separator and key.strip().lower() == name.lower():
            return value.strip()
    return None


# ---------------------------------------------------------------- P-8：配對（exit 3）


def _check_pairing(candidate_doc: dict[str, Any], pyin: PyInput) -> None:
    manifest = pyin.manifest
    version = candidate_doc["bundle_version"]
    pairing = manifest.get("pairing")
    if not isinstance(pairing, dict) or pairing.get("rule") != "exact":
        raise PairError(EXIT_PAIRING, "the pairing rule is not exact")
    values = (manifest.get("bundle_version"), pairing.get("cli_version"), pairing.get("daemon_version"),
              _get(manifest, "components", "cli", "version"), _get(manifest, "components", "daemon", "version"),
              _get(manifest, "components", "daemon", "package", "version"))
    if any(value != version for value in values):
        raise PairError(EXIT_PAIRING, "the python bundle versions differ from the candidate bundle_version")
    for rel in ("py/VERSION", f"{pyin.site}/VERSION"):
        if rel not in pyin.files:
            raise PairError(EXIT_SOURCE, "a VERSION file is missing")
        if _read(pyin.root / rel, "VERSION file", EXIT_SOURCE) != f"{version}\n".encode("utf-8"):
            raise PairError(EXIT_PAIRING, "a VERSION file differs from the candidate bundle_version")
    # 共同欄位：A 與 B 由同一 revision 建出，這些值必然相等；B 缺其中任何一項也算不成立。
    for key in ("contract_revision", "target"):
        if candidate_doc.get(key) is None or manifest.get(key) != candidate_doc.get(key):
            raise PairError(EXIT_PAIRING, f"the shared field {key} differs from the candidate")
    for key in ("assets", "supervisor"):
        theirs = _get(candidate_doc, "components", key)
        if theirs is None or _get(manifest, "components", key) != theirs:
            raise PairError(EXIT_PAIRING, f"the shared field components.{key} differs from the candidate")


# ---------------------------------------------------------------- 差異清單（P-9）與記錄值（P-6）


def _sw_core_diff(repo: Path, base_tag: str, base_commit: str, head: str, fp_head: str | None,
                  patch: bytes) -> dict[str, Any]:
    scope = ("sw_core", "serialwrapd.py")
    stat_raw = _git(repo, "diff", "diff", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames", "-z",
                    "--name-status", base_commit, head, "--", *scope, code=EXIT_SOURCE)
    num_raw = _git(repo, "diff", "diff", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames", "-z",
                   "--numstat", base_commit, head, "--", *scope, code=EXIT_SOURCE)
    status: dict[str, str] = {}
    fields = stat_raw.split(b"\0")
    for index in range(0, len(fields) - 1, 2):
        status[fields[index + 1].decode("utf-8", "surrogateescape")] = fields[index].decode("ascii", "replace")
    rows: list[dict[str, Any]] = []
    for item in num_raw.split(b"\0"):
        if not item:
            continue
        added, removed, name = item.decode("utf-8", "surrogateescape").split("\t", 2)
        rows.append({
            "path": name, "status": status.get(name, "M"),
            "added": int(added) if added.isdigit() else None,
            "removed": int(removed) if removed.isdigit() else None,
            "is_python": name.endswith(".py"),
        })
    rows.sort(key=lambda row: row["path"].encode("utf-8", "surrogateescape"))
    return {
        "schema_version": DIFF_SCHEMA,
        "base_tag": base_tag, "base_commit": base_commit, "revision": head,
        "code_fingerprint": {"base": code_fingerprint_from_git(repo, base_commit), "head": fp_head},
        "files": rows,
        "patch": {"path": PATCH_NAME, "sha256": _sha256(patch)},
    }


def _distributions(staging: Path, site: str) -> list[dict[str, str]]:
    """staging site-packages 內每個 ``*.dist-info/METADATA`` 的 Name 與 Version（靜態讀取，不啟動直譯器）。"""
    items: list[dict[str, str]] = []
    base = staging / site
    for name in sorted(os.listdir(base)):
        if not name.endswith(".dist-info"):
            continue
        text = _read(base / name / "METADATA", "dist-info METADATA", EXIT_SOURCE).decode("utf-8", "replace")
        dist, version = _header(text, "Name"), _header(text, "Version")
        if dist is None or version is None:
            raise PairError(EXIT_SOURCE, "a dist-info METADATA lacks Name or Version")
        items.append({"name": dist, "version": version})
    return sorted(items, key=lambda item: (item["name"].lower(), item["version"]))


def _stdlib_record(pyvenv: dict[str, str]) -> dict[str, Any]:
    """由 ``py/pyvenv.cfg`` 靜態推得 ``stdlib``／``platstdlib``：``<home 的上一層>/lib/python<主.次>``，不啟動直譯器。"""
    home = pyvenv.get("home", "")
    match = re.fullmatch(r"(\d+)\.(\d+)(?:\.\d+.*)?", pyvenv.get("version", ""))
    if not home.startswith("/") or match is None:
        raise PairError(EXIT_SOURCE, "pyvenv.cfg home or version is invalid")
    stdlib = os.path.join(os.path.dirname(home.rstrip("/")), "lib", f"python{match.group(1)}.{match.group(2)}")
    hashed = ab_pair_tree.stdlib_tree_hash(stdlib)
    if hashed is None:
        raise PairError(EXIT_SOURCE, "the stdlib directory derived from pyvenv.cfg does not exist")
    record: dict[str, Any] = {"stdlib": stdlib, "platstdlib": stdlib, "tree_sha256": hashed[0]}
    if hashed[1]:
        record["outside_tree_targets"] = hashed[1]
    return record


def _builder_revision() -> str | None:
    try:
        raw = _git(ROOT, "rev-parse", "rev-parse", "HEAD", code=EXIT_INTERNAL)
    except PairError:
        return None
    text = raw.decode("ascii", "replace").strip()
    return text if _HEX40.fullmatch(text) else None


# ---------------------------------------------------------------- 組裝


def _validate_schema(manifest: dict[str, Any]) -> None:
    """P-4：寫出後以 ``release_manifest.schema.json`` 驗證一次（比照 mkbundle；schema 取自 builder 所在 checkout）。"""
    try:
        import jsonschema
    except ImportError:
        raise PairError(EXIT_ENV, "jsonschema is unavailable") from None
    schema_path = ROOT / "contracts" / "release_manifest.schema.json"
    try:
        schema = json.loads(schema_path.read_text(encoding="utf-8"))
        errors = list(jsonschema.validators.validator_for(schema)(schema).iter_errors(manifest))
    except (OSError, ValueError):
        raise PairError(EXIT_SOURCE, "cannot validate the manifest against the release manifest schema") from None
    if errors:
        raise PairError(EXIT_SOURCE, "the pair manifest does not satisfy the release manifest schema")


def _check_cli_bytes(staging: Path, candidate_doc: dict[str, Any]) -> None:
    """P-2：A 包的 CLI 與 launcher 與 B manifest 宣告的 SHA256 逐位元組相同。"""
    for rel, declared in (("bin/serialwrap", _get(candidate_doc, "components", "cli", "sha256")),
                          ("bin/serialwrapd", _get(candidate_doc, "components", "daemon", "launcher", "sha256"))):
        if ab_pair_tree.sha256_regular(staging / rel) != declared:
            raise PairError(EXIT_PAIRING, "the pair CLI or launcher bytes differ from the candidate")
    declared = _get(candidate_doc, "components", "share", "helper", "sha256")
    if declared is not None and ab_pair_tree.sha256_regular(staging / ab_pair_tree.SHARE_HELPER) != declared:
        raise PairError(EXIT_PAIRING, "the pair share helper bytes differ from the candidate")


def _assemble(staging: Path, candidate: Path, candidate_doc: dict[str, Any], pyin: PyInput) -> None:
    for rel in ("bin/serialwrap", "bin/serialwrapd"):
        _copy(candidate / rel, staging / rel)
    if _get(candidate_doc, "components", "share") is not None:
        _copy(candidate / ab_pair_tree.SHARE_HELPER, staging / ab_pair_tree.SHARE_HELPER)
    _check_cli_bytes(staging, candidate_doc)
    version_text = f"{candidate_doc['bundle_version']}\n".encode("utf-8")
    for rel in pyin.files:
        kind = ab_pair_tree.classify(rel)
        if kind == "C-3":
            _write(staging / rel, version_text)
        elif kind in ("C-2", "C-4", "C-5"):
            _copy(pyin.root / rel, staging / rel)
        else:
            raise PairError(EXIT_SOURCE, "an input file has no assembly rule")


def build_pair(candidate: Path, py_bundle: Path | None, out: Path, *, repo: Path,
               base_tag: str = DEFAULT_BASE_TAG) -> PairResult:
    """建出 A 配對包；失敗一律以 ``PairError`` 中止，且不產生 ``out``。

    ``py_bundle`` 為 ``None`` 時在 ``repo`` 以 ``mkbundle.sh --stage 1`` 產生（測試以暫存 repo 已提交的替身取代）。
    """
    candidate, repo, out = Path(candidate), Path(repo), Path(out)
    if os.path.lexists(out):
        raise PairError(EXIT_INPUT, "--out already exists")
    candidate_bytes, candidate_doc = _load_candidate(candidate)
    head = _check_repo(repo, candidate_doc)
    base_commit = _resolve_base(repo, base_tag)
    version = candidate_doc["bundle_version"]

    os.makedirs(out.parent, exist_ok=True)
    scratch: list[Path] = []
    try:
        if py_bundle is None:
            work = Path(tempfile.mkdtemp(prefix=".mk-ab-pair-mkbundle-", dir=out.parent))
            scratch.append(work)
            py_root = _run_mkbundle(repo, version, work)
            head_after = _git(repo, "rev-parse", "rev-parse", "HEAD", code=EXIT_INPUT).decode("ascii", "replace").strip()
            if head_after != head:
                raise PairError(EXIT_INPUT, "the checkout HEAD changed while mkbundle ran")
        else:
            py_root = Path(py_bundle)
        _, py_manifest = _read_object(py_root / "release-manifest.json", "python bundle manifest", EXIT_SOURCE)

        _check_no_re2(py_root)                                         # P-7（exit 4）
        pyin = _classify_input(py_root, py_manifest)                   # P-15 的輸入分類（exit 5）
        _check_source(repo, head, candidate_doc, pyin)                 # P-14（exit 5）
        record_only = _check_pyyaml(pyin)                              # C-4（exit 5）
        _check_pairing(candidate_doc, pyin)                            # P-8（exit 3）

        staging = Path(tempfile.mkdtemp(prefix=f".{out.name}.staging-", dir=out.parent))
        scratch.append(staging)
        _assemble(staging, candidate, candidate_doc, pyin)

        # C-3：差異清單。先寫 patch，再寫記錄它的雜湊的差異 json。
        fp_head = code_fingerprint_from_git(repo, head)
        patch = _git(repo, "diff", "diff", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames",
                     "--src-prefix=a/", "--dst-prefix=b/", base_commit, head, "--", "sw_core", "serialwrapd.py",
                     code=EXIT_SOURCE)
        diff = _sw_core_diff(repo, base_tag, base_commit, head, fp_head, patch)
        _write(staging / PATCH_NAME, patch)
        _write(staging / DIFF_NAME, _json_bytes(diff))

        distributions = _distributions(staging, pyin.site)
        stdlib = _stdlib_record(pyin.pyvenv)

        entries, violation = ab_pair_tree.inventory(staging)           # L1 清單（含全域禁止；exit 5）
        if violation is not None:
            raise PairError(EXIT_SOURCE, violation)
        tree_bytes = _json_bytes({
            "schema_version": ab_pair_tree.TREE_SCHEMA,
            "files": entries,
            "metadata_files": list(ab_pair_tree.METADATA_FILES),
        })
        _write(staging / ab_pair_tree.TREE, tree_bytes)

        pair_bytes = _json_bytes({                                      # L2 配對記錄
            "schema_version": ab_pair_tree.PAIR_SCHEMA,
            "builder_git_revision": _builder_revision(),
            "candidate": {
                "manifest_sha256": _sha256(candidate_bytes), "bundle_version": version,
                "git_revision": candidate_doc["git_revision"], "stage": candidate_doc.get("stage"),
                "cli_sha256": _get(candidate_doc, "components", "cli", "sha256"),
                "launcher_sha256": _get(candidate_doc, "components", "daemon", "launcher", "sha256"),
            },
            "python": {"version": pyin.version, "runtime_sha256": _get(py_manifest, "components", "daemon", "runtime", "sha256")},
            "distributions": distributions,
            "sw_core": {
                "code_fingerprint": fp_head,
                "base_tag": base_tag, "base_commit": base_commit,
                "base_code_fingerprint": diff["code_fingerprint"]["base"],
                "diff_sha256": _sha256(_json_bytes(diff)), "patch_sha256": diff["patch"]["sha256"],
                "files_changed": len(diff["files"]),
            },
            "pyyaml": {"version": PYYAML_VERSION, "record_only": record_only},
            "stdlib": stdlib,
            "tree": {"path": ab_pair_tree.TREE, "sha256": _sha256(tree_bytes)},
        })
        _write(staging / ab_pair_tree.PAIR, pair_bytes)

        manifest = json.loads(json.dumps(py_manifest))                  # P-4：只改寫三處、新增 ab_pair 一個鍵
        manifest["components"]["cli"]["sha256"] = _get(candidate_doc, "components", "cli", "sha256")
        manifest["components"]["daemon"]["launcher"]["sha256"] = _get(
            candidate_doc, "components", "daemon", "launcher", "sha256")
        manifest["components"].pop("share", None)                       # 分享連線端與 CLI 同源：有無與雜湊都以 B 為準
        if (share := _get(candidate_doc, "components", "share")) is not None:
            manifest["components"]["share"] = share
        manifest["stage"] = ab_pair_tree.STAGE
        manifest["ab_pair"] = {"path": ab_pair_tree.PAIR, "sha256": _sha256(pair_bytes)}
        manifest.pop("retirement", None)
        _validate_schema(manifest)
        manifest_bytes = (json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode("utf-8")
        _write(staging / ab_pair_tree.MANIFEST, manifest_bytes)
        manifest_sha = _sha256(manifest_bytes)

        files, violation_code = ab_pair_tree.scan_tree(staging)         # 衍生檔 SHA256SUMS（P-5）
        if violation_code is not None:
            raise PairError(EXIT_SOURCE, "the staging tree holds a special file or a bytecode cache")
        digests = {rel: ab_pair_tree.sha256_regular(staging / rel) or "" for rel in files}
        _write(staging / ab_pair_tree.SUMS, ab_pair_tree.expected_sums(digests))

        # V-1～V-6：函式只有一份（tools/stage3/ab_pair_tree.py），以模組屬性呼叫；不符以結束碼 5 中止。
        verdict = ab_pair_tree.verify_pair_bundle(staging, anchor_sha256=manifest_sha)
        if not verdict.ok:
            raise PairError(EXIT_SOURCE, f"pair bundle verification failed at {verdict.step}")
        _check_cli_bytes(staging, candidate_doc)                        # P-2 的結束前重算

        if os.path.lexists(out):
            raise PairError(EXIT_INPUT, "--out already exists")
        os.chmod(staging, 0o755)
        os.rename(staging, out)
        scratch.remove(staging)
        return PairResult(out, manifest_sha)
    finally:
        for path in scratch:
            shutil.rmtree(path, ignore_errors=True)


# ---------------------------------------------------------------- CLI


class _Parser(argparse.ArgumentParser):
    def error(self, message: str) -> Any:             # argparse 的訊息含使用者輸入，改為受控字串
        raise PairError(EXIT_INPUT, "invalid command line arguments")


def _emit_failure(error: PairError) -> None:
    print(f"mk_ab_pair: {error.reason}", file=sys.stderr)
    if error.hint:
        print(f"mk_ab_pair: {error.hint}", file=sys.stderr)
    print(jsonio.dumps_compact({"ok": False, "exit_code": error.code, "reason": error.reason}))


def main(argv: Sequence[str] | None = None) -> int:
    parser = _Parser(description="同 CLI 的 A 配對包 builder（Stage 3 N2）", add_help=True)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--py-bundle", default=None)
    parser.add_argument("--base-tag", default=DEFAULT_BASE_TAG)
    try:
        args = parser.parse_args(list(sys.argv[1:] if argv is None else argv))
        py_bundle = None if args.py_bundle is None else Path(os.path.abspath(args.py_bundle))
        result = build_pair(Path(os.path.abspath(args.candidate)), py_bundle, Path(os.path.abspath(args.out)),
                            repo=Path(os.path.abspath(args.repo)), base_tag=args.base_tag)
    except PairError as error:
        _emit_failure(error)
        return error.code
    except Exception as exc:                        # noqa: BLE001 - 一律收斂為受控標籤
        _emit_failure(PairError(EXIT_INTERNAL, f"internal error: {exception_label(exc)}"))
        return EXIT_INTERNAL
    print(jsonio.dumps_compact({"ok": True, "out": str(result.out), "manifest_sha256": result.manifest_sha256}))
    return EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
