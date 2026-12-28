"""A 配對包（design-newwork §5.2 P-15）的部署樹清點與單向雜湊鏈驗證：builder 與 adapter 共用的唯一實作。

雜湊結構（依賴只往一個方向，沒有任何檔記錄自己或上層的雜湊）::

    L0 酬載   C-1～C-5 的全部檔
    L1 清單   ``ab-pair-tree.json``：L0 每一檔的 path／size／sha256／class；以固定欄位列出四個元資料檔名
    L2 配對   ``ab-pair.json``：L1 的雜湊與外部值
    L3 manifest ``release-manifest.json``：L2 的雜湊；其本身的雜湊由 A/B manifest 凍結（外部錨點）
    衍生      ``SHA256SUMS``：依實際檔案重算；沒有人記錄它的雜湊

``verify_pair_bundle`` 依序執行 V-1～V-6，任一步不符就停止並回報步驟代號；訊息只含受控字串。標準函式庫樹雜湊
（P-15「A 包以外」）是另一個函式，不併入 V-1～V-6。

本模組只用標準函式庫，不匯入任何受檢樹的模組，也不啟動任何行程；builder 與 adapter 都以模組屬性呼叫
``verify_pair_bundle``，使兩者共用同一份實作。
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import stat
from dataclasses import dataclass
from pathlib import Path
from typing import Any

PAIR_SCHEMA = "stage3-ab-pair.v1"
TREE_SCHEMA = "stage3-ab-pair-tree.v1"
STAGE = "ab-pair"
MANIFEST = "release-manifest.json"
SUMS = "SHA256SUMS"
PAIR = "ab-pair.json"
TREE = "ab-pair-tree.json"
# 元資料檔：四個精確檔名（不用萬用字元）。
METADATA_FILES = (SUMS, TREE, PAIR, MANIFEST)
# SHA256SUMS 的豁免只限根目錄的這兩個檔（與 mkbundle 相同，P-5）。
SUMS_EXEMPT = frozenset({MANIFEST, SUMS})

# 分享連線端（issue 414）；0.5.2 以前的 bundle 沒有。與 CLI 相同，A 包一律取候選 B 的位元組。
SHARE_HELPER = "bin/serialwrap-share-client"
_SITE = r"py/lib/python\d+\.\d+/site-packages"
_HEX64 = re.compile(r"[0-9a-f]{64}")
_CHUNK = 1 << 20

# 全域禁止（staging、--out、執行期清點；輸入端依快取規則剝除，不在此列）。
_FORBIDDEN_NAMES = frozenset({"sitecustomize.py", "usercustomize.py"})
_FORBIDDEN_SUFFIXES = (".pyc", ".pyo", ".pth")


@dataclass(frozen=True)
class PairVerdict:
    """驗證結果。``step`` 在通過時為 ``None``，失敗時為 ``"V-1"``～``"V-6"``（或標準函式庫檢查的 ``"STDLIB"``）。

    ``reason`` 只放受控字串（固定模板），不含路徑或例外訊息。
    """

    ok: bool
    step: str | None
    reason: str


def _pass() -> PairVerdict:
    return PairVerdict(True, None, "ok")


def _fail(step: str, reason: str) -> PairVerdict:
    return PairVerdict(False, step, reason)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_regular(path: str | Path) -> str | None:
    """regular file 的 SHA256；非一般檔或讀取失敗回 ``None``（先 lstat，絕不開啟 FIFO 等特殊檔）。"""
    try:
        if not stat.S_ISREG(os.lstat(path).st_mode):
            return None
        digest = hashlib.sha256()
        with open(path, "rb") as handle:
            for chunk in iter(lambda: handle.read(_CHUNK), b""):
                digest.update(chunk)
        return digest.hexdigest()
    except OSError:
        return None


def classify(rel: str) -> str | None:
    """酬載檔的類別（P-15 的 C-1～C-5）；不屬任何一類回 ``None``（未分類，一律拒收）。"""
    if rel in ("bin/serialwrap", "bin/serialwrapd", SHARE_HELPER):
        return "C-1"
    if rel == "py/serialwrapd.py" or rel.startswith("py/sw_core/") or re.match(rf"{_SITE}/sw_core/", rel):
        return "C-2"
    if rel in ("ab-pair-sw-core-diff.json", "ab-pair-sw-core.patch", "py/VERSION") or re.fullmatch(
            rf"{_SITE}/VERSION", rel):
        return "C-3"
    if re.match(rf"{_SITE}/yaml/", rel) or re.match(rf"{_SITE}/pyyaml-[^/]+\.dist-info/", rel, re.IGNORECASE):
        return "C-4"
    if rel in ("py/bin/python", "py/bin/python3", "py/pyvenv.cfg") or re.fullmatch(r"py/bin/python3\.\d+", rel):
        return "C-5"
    return None


def is_forbidden(rel: str) -> bool:
    """全域禁止：``__pycache__``、``*.pyc``／``*.pyo``／``*.pth``、``sitecustomize.py``、``usercustomize.py``。"""
    parts = rel.split("/")
    if "__pycache__" in parts:
        return True
    name = parts[-1]
    return name in _FORBIDDEN_NAMES or name.endswith(_FORBIDDEN_SUFFIXES)


def scan_tree(root: str | Path) -> tuple[dict[str, int], str | None]:
    """以 lstat 走訪 bundle 根，不跟隨連結、不開啟任何檔案。

    回傳 ``({一般檔相對路徑: 大小}, 違規代碼)``；違規代碼為 ``None`` 表示只有目錄與一般檔案，且沒有任何
    ``__pycache__`` 目錄（空的也算）。違規代碼：``special``（symlink、裝置檔、FIFO 等）、``cache``（全域禁止的目錄）。
    """
    files: dict[str, int] = {}
    stack: list[tuple[str, str]] = [(os.fspath(root), "")]
    while stack:
        directory, prefix = stack.pop()
        try:
            with os.scandir(directory) as iterator:
                entries = list(iterator)
        except OSError:
            return files, "special"
        for entry in entries:
            rel = prefix + entry.name
            try:
                mode = entry.stat(follow_symlinks=False).st_mode
            except OSError:
                return files, "special"
            if stat.S_ISDIR(mode):
                if entry.name == "__pycache__":
                    return files, "cache"
                stack.append((entry.path, rel + "/"))
            elif stat.S_ISREG(mode):
                files[rel] = entry.stat(follow_symlinks=False).st_size
            else:
                return files, "special"
    return files, None


def inventory(root: str | Path) -> tuple[list[dict[str, Any]], str | None]:
    """L1 清單的檔案項目（依路徑位元組排序）；元資料檔不列入。回傳 ``(項目, 違規原因或 None)``。

    違規原因是固定的受控字串：特殊檔、全域禁止的項目、未分類的檔、讀取失敗。
    """
    files, violation = scan_tree(root)
    if violation == "special":
        return [], "non-regular file in the pair bundle"
    if violation == "cache":
        return [], "bytecode cache directory in the pair bundle"
    entries: list[dict[str, Any]] = []
    for rel in sorted(files, key=lambda item: item.encode("utf-8")):
        if rel in METADATA_FILES:
            continue
        if is_forbidden(rel):
            return [], "forbidden file in the pair bundle"
        kind = classify(rel)
        if kind is None:
            return [], "unclassified file in the pair bundle"
        digest = sha256_regular(Path(root) / rel)
        if digest is None:
            return [], "unreadable file in the pair bundle"
        entries.append({"path": rel, "size": files[rel], "sha256": digest, "class": kind})
    return entries, None


def expected_sums(files: dict[str, str]) -> bytes:
    """P-5：依實際檔案的 ``{相對路徑: sha256}`` 重算 SHA256SUMS；只豁免根目錄的 manifest 與自身。"""
    rows = sorted((rel for rel in files if rel not in SUMS_EXEMPT), key=lambda item: item.encode("utf-8"))
    return "".join(f"{files[rel]}  {rel}\n" for rel in rows).encode("utf-8")


def _load_object(data: bytes) -> dict[str, Any] | None:
    try:
        value = json.loads(data.decode("utf-8"))
    except (UnicodeError, ValueError, RecursionError):
        return None
    return value if isinstance(value, dict) else None


def _read_regular(path: Path) -> bytes | None:
    try:
        if not stat.S_ISREG(os.lstat(path).st_mode):
            return None
        with open(path, "rb") as handle:
            return handle.read()
    except OSError:
        return None


def _version_files(root: Path) -> list[Path]:
    """``py/VERSION`` 與 site-packages 的 ``VERSION``（後者依目錄名分類，不啟動直譯器）。"""
    found = [root / "py" / "VERSION"]
    lib = root / "py" / "lib"
    try:
        names = sorted(name for name in os.listdir(lib) if re.fullmatch(r"python\d+\.\d+", name))
    except OSError:
        return found
    found.extend(lib / name / "site-packages" / "VERSION" for name in names)
    return found


def _manifest_problem(root: Path, manifest: dict[str, Any]) -> str | None:
    """V-2 的內容核對：P-4（A 包 manifest 的形狀）、P-8（版本配對）與 ``ab_pair.path``。回傳受控原因或 ``None``。"""
    if manifest.get("stage") != STAGE:
        return "manifest stage is not ab-pair"
    if "retirement" in manifest:
        return "manifest carries a retirement marker"
    ab_pair = manifest.get("ab_pair")
    if (not isinstance(ab_pair, dict) or ab_pair.get("path") != PAIR
            or not isinstance(ab_pair.get("sha256"), str) or _HEX64.fullmatch(ab_pair["sha256"]) is None):
        return "manifest ab_pair record is invalid"
    components = manifest.get("components")
    daemon = components.get("daemon") if isinstance(components, dict) else None
    cli = components.get("cli") if isinstance(components, dict) else None
    if not isinstance(daemon, dict) or not isinstance(cli, dict) or daemon.get("implementation") != "python":
        return "manifest daemon is not python"
    version = manifest.get("bundle_version")
    pairing = manifest.get("pairing")
    if (not isinstance(version, str) or not version or not isinstance(pairing, dict)
            or pairing.get("rule") != "exact" or pairing.get("cli_version") != version
            or pairing.get("daemon_version") != version):
        return "manifest version pairing is not exact"
    for path in _version_files(root):
        data = _read_regular(path)
        if data is not None and data != f"{version}\n".encode("utf-8"):
            return "VERSION file differs from the bundle version"
    if _read_regular(root / "py" / "VERSION") is None:
        return "py/VERSION is missing"
    launcher = daemon.get("launcher")
    for label, component, rel in (("cli", cli, "bin/serialwrap"),
                                  ("launcher", launcher, "bin/serialwrapd")):
        declared = component.get("sha256") if isinstance(component, dict) else None
        if declared is None or declared != sha256_regular(root / rel):
            return f"{label} bytes differ from the manifest"
    return None


def _entries_shape_problem(tree: dict[str, Any]) -> str | None:
    """V-4 的形狀核對：路徑排序且不重複；沒有項目落在元資料檔名上；元資料檔名欄位恰為那四個名稱。"""
    entries = tree.get("files")
    if not isinstance(entries, list):
        return "tree has no file list"
    paths: list[str] = []
    for item in entries:
        if (not isinstance(item, dict) or set(item) != {"path", "size", "sha256", "class"}
                or not isinstance(item["path"], str) or not isinstance(item["class"], str)
                or not isinstance(item["sha256"], str) or isinstance(item["size"], bool)
                or not isinstance(item["size"], int)):
            return "tree entry is malformed"
        paths.append(item["path"])
    if paths != sorted(paths, key=lambda value: value.encode("utf-8")) or len(set(paths)) != len(paths):
        return "tree paths are not sorted and unique"
    if set(paths) & set(METADATA_FILES):
        return "tree lists a metadata file"
    names = tree.get("metadata_files")
    if not isinstance(names, list) or sorted(names) != sorted(METADATA_FILES) or len(names) != len(METADATA_FILES):
        return "tree metadata names are not the four fixed names"
    return None


def verify_pair_bundle(bundle: str | Path, *, anchor_sha256: str) -> PairVerdict:
    """V-1～V-6：builder 在 staging 改名前執行一次；adapter 在啟動 A daemon 前、全部案例結束後各執行一次。

    ``anchor_sha256`` 是 release manifest 的外部錨點（builder stdout 的 ``manifest_sha256``，或 A/B manifest 凍結的
    ``sides[0].release_manifest.sha256``）。manifest 的 SHA256 一律以當下從磁碟讀到的位元組重算，不沿用載入時的值。
    """
    root = Path(bundle)
    # V-1：四個元資料檔都存在，而且都是一般檔案。
    raw: dict[str, bytes] = {}
    for name in METADATA_FILES:
        data = _read_regular(root / name)
        if data is None:
            return _fail("V-1", "a metadata file is missing or is not a regular file")
        raw[name] = data
    # V-2：manifest 的 SHA256 等於外部錨點；內容核對 P-4、P-8 與 ab_pair.path。
    if sha256_bytes(raw[MANIFEST]) != anchor_sha256:
        return _fail("V-2", "manifest sha256 differs from the anchor")
    manifest = _load_object(raw[MANIFEST])
    if manifest is None:
        return _fail("V-2", "manifest is not a JSON object")
    problem = _manifest_problem(root, manifest)
    if problem is not None:
        return _fail("V-2", problem)
    # V-3：ab-pair.json 的 SHA256 等於 manifest 的 ab_pair.sha256；內容核對 schema_version 與 tree.path。
    if sha256_bytes(raw[PAIR]) != manifest["ab_pair"]["sha256"]:
        return _fail("V-3", "ab-pair.json sha256 differs from the manifest record")
    pair = _load_object(raw[PAIR])
    tree_ref = pair.get("tree") if pair is not None else None
    if (pair is None or pair.get("schema_version") != PAIR_SCHEMA or not isinstance(tree_ref, dict)
            or tree_ref.get("path") != TREE or not isinstance(tree_ref.get("sha256"), str)):
        return _fail("V-3", "ab-pair.json content is invalid")
    # V-4：ab-pair-tree.json 的 SHA256 等於 ab-pair.json 的 tree.sha256；形狀核對。
    if sha256_bytes(raw[TREE]) != tree_ref["sha256"]:
        return _fail("V-4", "tree sha256 differs from the ab-pair.json record")
    tree = _load_object(raw[TREE])
    if tree is None:
        return _fail("V-4", "tree is not a JSON object")
    problem = _entries_shape_problem(tree)
    if problem is not None:
        return _fail("V-4", problem)
    # V-5：實際的一般檔案集合恰好等於清單項目 ∪ 元資料檔；每個項目的大小、SHA256、類別相同；全域禁止。
    files, violation = scan_tree(root)
    if violation is not None:
        return _fail("V-5", "special file or bytecode cache in the pair bundle")
    digests: dict[str, str] = {}
    listed = {item["path"]: item for item in tree["files"]}
    if set(files) != set(listed) | set(METADATA_FILES):
        return _fail("V-5", "file set differs from the tree inventory")
    for rel in files:
        if is_forbidden(rel):
            return _fail("V-5", "forbidden file in the pair bundle")
        digest = sha256_regular(root / rel)
        if digest is None:
            return _fail("V-5", "a file cannot be read")
        digests[rel] = digest
        if rel in listed:
            item = listed[rel]
            if item["size"] != files[rel] or item["sha256"] != digest or item["class"] != classify(rel):
                return _fail("V-5", "a file differs from the tree inventory")
    # V-6：依 P-5 規則從實際檔案重算 SHA256SUMS，與檔案內容逐位元組相同。
    if raw[SUMS] != expected_sums(digests):
        return _fail("V-6", "SHA256SUMS differs from the recomputed value")
    return _pass()


# ---------------------------------------------------------------- 標準函式庫樹雜湊（P-15「A 包以外」）


def stdlib_tree_hash(root: str | Path) -> tuple[str, list[str]] | None:
    """標準函式庫樹的雜湊與樹外目標；目錄不存在或不是目錄時回 ``None``。

    涵蓋全部一般檔案（含其 ``__pycache__``）；樹內的 symlink 記錄連結字串，並以 realpath 讀取目標內容一併計入，
    目標在樹外的另列（回傳的第二個值，已排序去重）。不跟隨目錄連結；讀不到的檔記為固定標記，不拋例外。
    純靜態：不啟動直譯器。
    """
    base = os.fspath(root)
    if not os.path.isdir(base):
        return None
    real_base = os.path.realpath(base)
    records: list[tuple[bytes, bytes]] = []
    outside: set[str] = set()

    def link_record(path: str, rel: str) -> bytes:
        target_text = os.readlink(path)
        real = os.path.realpath(path)
        inside = real == real_base or real.startswith(real_base + os.sep)
        if os.path.isfile(real):
            kind, content = "file", sha256_regular(real) or "unreadable"
        elif os.path.isdir(real):
            kind, content = "dir", "-"
        else:
            kind, content = "missing", "-"
        if not inside:
            outside.add(real)
        where = "-" if inside else real
        return "\0".join(["L", rel, target_text, kind, content, where]).encode("utf-8", "surrogateescape")

    for directory, dirnames, filenames in os.walk(base, followlinks=False):
        dirnames.sort()
        rel_dir = os.path.relpath(directory, base)
        rel_dir = "" if rel_dir == "." else rel_dir.replace(os.sep, "/") + "/"
        for name in list(dirnames):
            full = os.path.join(directory, name)
            if os.path.islink(full):
                dirnames.remove(name)
                rel = rel_dir + name
                records.append((rel.encode("utf-8", "surrogateescape"), link_record(full, rel)))
        for name in sorted(filenames):
            full = os.path.join(directory, name)
            rel = rel_dir + name
            key = rel.encode("utf-8", "surrogateescape")
            if os.path.islink(full):
                records.append((key, link_record(full, rel)))
                continue
            digest = sha256_regular(full)
            if digest is None:
                digest = "unreadable"
            records.append((key, "\0".join(["F", rel, digest]).encode("utf-8", "surrogateescape")))
    records.sort(key=lambda item: item[0])
    tree_digest = hashlib.sha256()
    for _, line in records:
        tree_digest.update(line)
        tree_digest.update(b"\n")
    return tree_digest.hexdigest(), sorted(outside)


def verify_stdlib_tree(bundle: str | Path) -> PairVerdict:
    """依 ``ab-pair.json`` 記錄的路徑重算標準函式庫樹雜湊；不同、或目錄不存在就判失敗（附加保護，只會誤拒）。

    呼叫端須先讓 ``verify_pair_bundle`` 通過（確保 ``ab-pair.json`` 屬於已驗證的雜湊鏈）。
    """
    data = _read_regular(Path(bundle) / PAIR)
    pair = _load_object(data) if data is not None else None
    record = pair.get("stdlib") if pair is not None else None
    if (not isinstance(record, dict) or not isinstance(record.get("stdlib"), str)
            or not isinstance(record.get("tree_sha256"), str)):
        return _fail("STDLIB", "ab-pair.json has no stdlib record")
    current = stdlib_tree_hash(record["stdlib"])
    if current is None:
        return _fail("STDLIB", "the recorded stdlib directory is missing")
    if current[0] != record["tree_sha256"]:
        return _fail("STDLIB", "the stdlib tree hash differs from the recorded value")
    return _pass()


__all__ = [
    "METADATA_FILES", "PAIR", "PAIR_SCHEMA", "PairVerdict", "STAGE", "SUMS", "TREE", "TREE_SCHEMA", "MANIFEST",
    "classify", "expected_sums", "inventory", "is_forbidden", "scan_tree", "sha256_bytes", "sha256_regular",
    "stdlib_tree_hash", "verify_pair_bundle", "verify_stdlib_tree",
]
