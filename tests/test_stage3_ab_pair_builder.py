# tests/test_stage3_ab_pair_builder.py
"""Stage 3 N2：同 CLI 的 A 配對包 builder 的紅燈測試（design-newwork §5.2～§5.4，AP 列）。

被測物（尚不存在，本檔刻意全紅）：

- ``scripts/rust/mk_ab_pair.py``：``main(argv) -> int``（結束碼 0／2／3／4／5／6，見 §5.3）；
- ``tools/stage3/ab_pair_tree.py``：V-1～V-6 的共用實作 ``verify_pair_bundle(bundle, *, anchor_sha256)``。

做法：

- 以 ``tests/fakes_ab_pair.py`` 在暫存目錄合成完整輸入（暫存 git repo、候選 B、Stage 1 Python bundle，版面比照 v0.5.1
  正式 tarball）；不跑 cargo、不跑 mkbundle（以已提交進暫存 repo 的 ``scripts/rust/mkbundle.sh`` 替身取代）。
- 一律同行程呼叫 ``main(argv)``，以 ``capfd`` 取輸出；所有 git／直譯器子行程都收在 ``fakes_ab_pair``。
- 每個「拒收」測試先確認同一 fixture 的乾淨版本會 exit 0（避免非零來自 fixture 缺陷），再做單一變動。
- 被測模組一律在函式內延遲載入，使紅燈是各測試各自的失敗而不是收集錯誤。

本檔為 posix_only、memory_only（依 §5.4 表）：測試本身只用暫存檔與替身；git／直譯器子行程在 ``fakes_ab_pair`` 內。
"""
from __future__ import annotations

import copy
import hashlib
import importlib
import json
import os
import re
import shutil
import sys
import tempfile
from pathlib import Path
from typing import Any, Callable

import pytest

import fakes_ab_pair as fp
import fakes_suites as fs

pytestmark = [pytest.mark.posix_only, pytest.mark.memory_only]

SITE = fp.SITE
METADATA = set(fp.METADATA_FILES)
BAD_VERSION = "3.99.0"


# ---------------------------------------------------------------- 共用工具


def _clean(factory: Any, **kwargs: Any) -> None:
    """同一 fixture 的乾淨版本必須成功（記憶化）。"""
    fp.assert_clean_ok(factory, **kwargs)


def _world(tmp_path: Path, **kwargs: Any) -> fp.World:
    return fp.make_world(tmp_path / "w", **kwargs)


def _reject(world: fp.World, capfd: Any, code: int, **argv_kwargs: Any) -> fp.Run:
    run = fp.run_builder(world.argv(**argv_kwargs), capfd)
    assert run.rc == code, f"預期 exit {code}，實得 {run.rc}；stderr 尾端={run.stderr[-300:]!r}"
    assert not world.out.exists(), "拒收時不得產生 --out"
    return run


def _class_of(rel: str) -> str:
    """測試端對路徑的分類（§5.2 P-15 的 C-1～C-5）。"""
    if rel in ("bin/serialwrap", "bin/serialwrapd", "bin/serialwrap-share-client"):
        return "C-1"
    if rel.startswith(("py/sw_core/", f"{SITE}/sw_core/")) or rel == "py/serialwrapd.py":
        return "C-2"
    if rel in ("ab-pair-sw-core-diff.json", "ab-pair-sw-core.patch", "py/VERSION", f"{SITE}/VERSION"):
        return "C-3"
    if rel.startswith(f"{SITE}/yaml/") or re.match(rf"{re.escape(SITE)}/pyyaml-[^/]+\.dist-info/", rel, re.I):
        return "C-4"
    if rel in ("py/bin/python", "py/bin/python3", "py/bin/python3.12", "py/pyvenv.cfg"):
        return "C-5"
    raise AssertionError(f"測試端無法分類：{rel}")


def _is_stripped(rel: str) -> bool:
    """§5.2「剝除」類：快取規則範圍內的項目，以及 mkbundle 的已知附帶產物。"""
    if "__pycache__" in rel.split("/") or rel.endswith(".pyc"):
        return True
    if rel.startswith(("py/bin/pip", "py/bin/activate", "py/include/")) or rel == "py/bin/Activate.ps1":
        return True
    if rel == "THIRD-PARTY-LICENSES.txt":
        return True
    return rel.startswith(f"{SITE}/pip/") or bool(re.match(rf"{re.escape(SITE)}/pip-[^/]+\.dist-info/", rel))


def _cache_files(root: Path) -> list[str]:
    return sorted(p.relative_to(root).as_posix() for p in Path(root).rglob("*")
                  if "__pycache__" in p.parts or p.name.endswith(".pyc"))


def _file_set(root: Path) -> set[str]:
    return {p.relative_to(root).as_posix() for p in Path(root).rglob("*") if p.is_file()}


def _marker(python: Path, *, sw_core_dir: str | None) -> Any:
    """以 ``python -I -B`` 匯入 ``sw_core.marker_mod`` 並印出 ``marker()``；``sw_core_dir`` 為 None 時走 site-packages。"""
    prefix = f"import sys; sys.path.insert(0, {sw_core_dir!r}); " if sw_core_dir else ""
    return fp.run_pack_python(python, prefix + "import sw_core.marker_mod as m; print(m.marker())")


# ---------------------------------------------------------------- 1. 正向：位元組、manifest、SHA256SUMS


def test_pair_copies_cli_and_launcher_bytes(tmp_path, capfd):
    world = _world(tmp_path)
    fp.build_ok(world, capfd)
    b = world.candidate_manifest()
    for name in ("serialwrap", "serialwrapd"):
        assert (world.out / "bin" / name).read_bytes() == (world.candidate / "bin" / name).read_bytes(), name
        assert (world.out / "bin" / name).read_bytes() != (world.py_bundle / "bin" / name).read_bytes(), \
            "A 的位元組必須來自候選 B，不是 Stage 1 bundle"
    a = fp.manifest_of(world.out)
    assert a["components"]["cli"]["sha256"] == b["components"]["cli"]["sha256"]
    assert a["components"]["daemon"]["launcher"]["sha256"] == b["components"]["daemon"]["launcher"]["sha256"]


@pytest.mark.parametrize("in_a, in_b", [(True, True), (True, False), (False, True)], ids=["both", "py_only", "candidate_only"])
def test_pair_share_helper_follows_the_candidate(tmp_path, capfd, in_a, in_b):
    """分享連線端與 CLI 同源：有無、位元組與 manifest 宣告都以候選 B 為準。"""
    world = _world(tmp_path)
    rel = "bin/serialwrap-share-client"

    def declare(root: Path, data: bytes) -> Callable[[dict[str, Any]], None]:
        (root / rel).write_bytes(data)
        digest = fp.sha256_file(root / rel)
        return lambda doc: doc["components"].update(share={"helper": {"path": rel, "sha256": digest}})

    if in_a:
        edit = declare(world.py_bundle, b"helper from the python bundle")
        path = world.py_bundle / "release-manifest.json"
        doc = json.loads(path.read_text(encoding="utf-8"))
        edit(doc)
        path.write_text(json.dumps(doc), encoding="utf-8")
    if in_b:
        world.rewrite_candidate(declare(world.candidate, b"helper from the candidate"))
    fp.build_ok(world, capfd)
    a = fp.manifest_of(world.out)
    assert a["components"].get("share") == world.candidate_manifest()["components"].get("share")
    assert (world.out / rel).exists() == in_b
    if in_b:
        assert (world.out / rel).read_bytes() == b"helper from the candidate"


@pytest.mark.parametrize("variant", ["missing", "digest"])
def test_pair_rejects_a_candidate_with_a_broken_share_helper(tmp_path, tmp_path_factory, capfd, variant):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    rel = "bin/serialwrap-share-client"
    if variant == "digest":
        (world.candidate / rel).write_bytes(b"other bytes")
    world.rewrite_candidate(lambda doc: doc["components"].update(share={"helper": {"path": rel, "sha256": "0" * 64}}))
    _reject(world, capfd, 2 if variant == "missing" else 3)


def test_pair_manifest_fields_rewritten(tmp_path, capfd):
    world = _world(tmp_path)
    fp.build_ok(world, capfd)
    a = fp.manifest_of(world.out)
    b = world.candidate_manifest()
    assert a["stage"] == "ab-pair"
    assert "retirement" not in a
    assert a["components"]["daemon"]["implementation"] == "python"
    assert a["components"]["daemon"]["code_fingerprint"] == world.py.manifest()["components"]["daemon"]["code_fingerprint"]
    version = b["bundle_version"]
    assert a["bundle_version"] == version
    assert a["pairing"] == {"rule": "exact", "cli_version": version, "daemon_version": version}
    assert (world.out / "py/VERSION").read_text(encoding="utf-8") == f"{version}\n"
    # P-4：以 Stage 1 manifest 為底，只改寫三處、新增 ab_pair 一個鍵，其餘不變。
    expected = copy.deepcopy(world.py.manifest())
    expected["components"]["cli"]["sha256"] = b["components"]["cli"]["sha256"]
    expected["components"]["daemon"]["launcher"]["sha256"] = b["components"]["daemon"]["launcher"]["sha256"]
    expected["stage"] = "ab-pair"
    ab_pair = a.pop("ab_pair")
    assert ab_pair == {"path": "ab-pair.json", "sha256": fp.sha256_file(world.out / "ab-pair.json")}
    assert a == expected


def test_pair_manifest_passes_ab_manifest_side_checks(tmp_path, capfd):
    from tools.stage3 import ab_manifest

    world = _world(tmp_path, version="1.0.0")
    run = fp.build_ok(world, capfd)
    repo = tmp_path / "ab-repo"
    fs.l15_manifest(repo)
    path = fp.graft_pair(repo, world, world.out, run.last["manifest_sha256"])
    manifest = ab_manifest.load_manifest(path, repo_root=repo)
    side_a = next(side for side in manifest.sides if side.label == "A")
    side_b = next(side for side in manifest.sides if side.label == "B")
    assert (side_a.role, side_b.role) == ("baseline", "candidate")
    assert side_a.manifest_doc["components"]["daemon"]["implementation"] == "python"
    assert side_b.manifest_doc["components"]["daemon"]["implementation"] == "rust"
    assert side_a.manifest_doc["components"]["cli"]["sha256"] == side_b.manifest_doc["components"]["cli"]["sha256"]
    assert ab_manifest.verify_bundle(side_a.bundle_dir, side_a.manifest_doc, label="A") == []
    assert side_a.release_manifest.sha256 == run.last["manifest_sha256"]


def test_pair_sha256sums_complete(tmp_path, capfd):
    world = _world(tmp_path)
    fp.build_ok(world, capfd)
    out = world.out
    sums = (out / "SHA256SUMS").read_text(encoding="utf-8")
    assert sums == fp.expected_sums(out), "SHA256SUMS 須依實際檔案重算（只豁免根目錄的 manifest 與自身）"
    listed = {line.split("  ", 1)[1] for line in sums.splitlines()}
    assert listed == _file_set(out) - {"release-manifest.json", "SHA256SUMS"}
    assert {"ab-pair.json", "ab-pair-tree.json", "ab-pair-sw-core-diff.json", "ab-pair-sw-core.patch"} <= listed
    own = fp.sha256_file(out / "SHA256SUMS").encode("ascii")
    holders = [rel for rel in fp.out_files(out) if rel != "SHA256SUMS" and own in (out / rel).read_bytes()]
    assert holders == [], f"任何檔都不得記錄 SHA256SUMS 的雜湊：{holders}"


# ---------------------------------------------------------------- 2. P-1／P-13：輸入不合法（exit 2）


def test_pair_rejects_revision_mismatch(tmp_path, tmp_path_factory, capfd):
    _clean(tmp_path_factory)
    world = _world(tmp_path)

    def retarget(manifest: dict[str, Any]) -> None:
        manifest["git_revision"] = world.base_commit
        manifest["components"]["cli"]["git_revision"] = world.base_commit
        manifest["components"]["daemon"]["git_revision"] = world.base_commit

    world.rewrite_candidate(retarget)
    _reject(world, capfd, 2)


def test_pair_rejects_dirty_sw_core(tmp_path, tmp_path_factory, capfd):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    (world.repo / "sw_core" / "mod_a.py").write_text("VALUE = 99\n", encoding="utf-8")
    assert fp.git(world.repo, "status", "--porcelain", "--untracked-files=all") != ""
    _reject(world, capfd, 2)


@pytest.mark.parametrize("stage", ["1A", "ab-pair"], ids=["stage_1A", "stage_ab_pair"])
def test_pair_rejects_python_daemon_candidate(tmp_path, tmp_path_factory, capfd, stage):
    _clean(tmp_path_factory)
    world = _world(tmp_path, candidate_stage=stage)
    assert world.candidate_manifest()["components"]["daemon"]["implementation"] == "python"
    assert world.candidate_manifest()["stage"] == stage
    _reject(world, capfd, 2)


@pytest.mark.parametrize("stage", ["rust-2", "3"], ids=["rust-2", "stage-3"])
def test_pair_accepts_stage2_and_stage3_candidates(tmp_path, capfd, stage):
    world = _world(tmp_path, candidate_stage=stage)
    b = world.candidate_manifest()
    assert b["components"]["daemon"]["implementation"] == "rust"
    assert ("retirement" in b) == (stage == "3"), "fixture 形狀：只有 stage 3 的 B 帶退役標記"
    fp.build_ok(world, capfd)
    a = fp.manifest_of(world.out)
    assert "retirement" not in a
    assert a["stage"] == "ab-pair"


@pytest.mark.parametrize("variant", ["untracked_py", "untracked_txt", "modified"])
def test_pair_dirty_checkout_rejected(tmp_path, tmp_path_factory, capfd, variant):
    _clean(tmp_path_factory)
    _clean(tmp_path_factory, mode="mkbundle")
    world = _world(tmp_path)
    if variant == "untracked_py":
        (world.repo / "sw_core" / "extra_untracked.py").write_text("X = 1\n", encoding="utf-8")
    elif variant == "untracked_txt":
        (world.repo / "sw_core" / "notes.txt").write_text("未追蹤的備註\n", encoding="utf-8")
    else:
        (world.repo / "sw_core" / "mod_a.py").write_text("VALUE = 3\n", encoding="utf-8")
    assert fp.git(world.repo, "status", "--porcelain", "--untracked-files=all") != ""
    for mode in ("py-bundle", "mkbundle"):
        _reject(world, capfd, 2, mode=mode)
    assert world.mkbundle_calls() == [], "髒 checkout 必須在呼叫 mkbundle 之前就中止"


# ---------------------------------------------------------------- 3. P-2／P-8：配對（exit 3）


def test_pair_cli_bytes_mismatch_blocks(tmp_path, tmp_path_factory, capfd, monkeypatch):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    fired = fp.after_copy_hook(monkeypatch, "serialwrap", fp.corrupt_last_byte)
    _reject(world, capfd, 3)
    assert fired, "注入未觸發：builder 必須以 shutil.copy／copy2／copyfile 複製 bin/serialwrap"


def _mut_py_version_file(w: fp.World) -> None:
    w.py.write_file("py/VERSION", "9.9.9\n")
    w.py.refresh()


def _mut_manifest(path: tuple[str, ...], value: str) -> Callable[[fp.World], None]:
    def mutate(w: fp.World) -> None:
        def edit(manifest: dict[str, Any]) -> None:
            node = manifest
            for key in path[:-1]:
                node = node[key]
            node[path[-1]] = value
        w.py.edit_manifest(edit, refresh=True)
    return mutate


@pytest.mark.parametrize("variant", ["py_version_file", "pairing_cli_version", "pairing_daemon_version", "bundle_version"])
def test_pair_version_mismatch_blocks(tmp_path, tmp_path_factory, capfd, variant):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    mutations = {
        "py_version_file": _mut_py_version_file,
        "pairing_cli_version": _mut_manifest(("pairing", "cli_version"), "9.9.9"),
        "pairing_daemon_version": _mut_manifest(("pairing", "daemon_version"), "9.9.9"),
        "bundle_version": _mut_manifest(("bundle_version",), "9.9.9"),
    }
    mutations[variant](world)
    _reject(world, capfd, 3)       # 不靜默改寫成相同


def _mut_remove_candidate_supervisor(w: fp.World) -> None:
    w.rewrite_candidate(lambda m: m["components"].pop("supervisor"))


@pytest.mark.parametrize("variant", [
    "contract_revision", "target", "assets_profiles", "supervisor_task_xml", "missing_in_candidate"])
def test_pair_shared_fields_must_equal_candidate(tmp_path, tmp_path_factory, capfd, variant):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    mutations: dict[str, Callable[[fp.World], None]] = {
        "contract_revision": _mut_manifest(("contract_revision",), "0" * 40),
        "target": _mut_manifest(("target",), "aarch64-unknown-linux-gnu"),
        "assets_profiles": _mut_manifest(("components", "assets", "profiles_sha256"), "0" * 64),
        "supervisor_task_xml": _mut_manifest(("components", "supervisor", "task_xml_template_sha256"), "0" * 64),
        "missing_in_candidate": _mut_remove_candidate_supervisor,
    }
    mutations[variant](world)
    _reject(world, capfd, 3)


# ---------------------------------------------------------------- 4. P-7：re2（exit 4）


@pytest.mark.parametrize("variant", ["module", "dist_info"])
def test_pair_rejects_re2_in_venv(tmp_path, tmp_path_factory, capfd, variant):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    if variant == "module":
        world.py.write_file(f"{SITE}/re2.py", "# 假 re2\n")
    else:
        world.py.write_file(f"{SITE}/google_re2-1.1.dist-info/METADATA", "Metadata-Version: 2.1\nName: google-re2\nVersion: 1.1\n")
    world.py.refresh()
    _reject(world, capfd, 4)       # P-7 在分類之前判斷，所以不是未分類的 exit 5


# ---------------------------------------------------------------- 5. P-6／P-9：記錄


def test_pair_records_installed_distributions(tmp_path, capfd):
    world = _world(tmp_path)
    fp.build_ok(world, capfd)
    distributions = fp.pair_json(world.out)["distributions"]
    names = [item["name"] for item in distributions]
    assert names == sorted(names, key=str.lower), "依名稱排序"
    assert "PyYAML" in names, "名稱取自 METADATA 的 Name（不是 dist-info 目錄名）"
    assert {item["name"].lower().replace("_", "-") for item in distributions}.isdisjoint({"google-re2"})
    assert [(item["name"], item["version"]) for item in distributions] == [("PyYAML", fp.PYYAML_VERSION)], \
        "pip 屬剝除類，staging 內只剩 PyYAML"


def test_pair_sw_core_diff_against_base_tag(tmp_path, capfd):
    world = _world(tmp_path)
    fp.build_ok(world, capfd)
    out = world.out
    diff = fp.read_json(out / "ab-pair-sw-core-diff.json")
    assert diff["base_tag"] == fp.BASE_TAG
    assert diff["base_commit"] == world.base_commit
    assert diff["revision"] == world.head
    rows = fp.find_rows(diff, {"path", "status", "added", "removed", "is_python"})
    by_path = {row["path"]: row for row in rows}
    assert set(by_path) == {"sw_core/mod_a.py", "sw_core/assets/skill/SKILL.md"}
    assert by_path["sw_core/mod_a.py"]["is_python"] is True
    assert by_path["sw_core/assets/skill/SKILL.md"]["is_python"] is False
    for row in rows:
        assert (row["added"], row["removed"]) == (1, 1), row
    base_dir = tmp_path / "base-sw-core"
    for rel, data in world.files_base.items():
        if rel.startswith("sw_core/"):
            fp.write(base_dir / rel, data)
    base_fp = fp.code_fingerprint(base_dir / "sw_core")
    head_fp = fp.manifest_of(out)["components"]["daemon"]["code_fingerprint"]
    assert base_fp != head_fp
    values = fp.string_values(diff)
    assert {base_fp, head_fp} <= values, "差異 json 須記錄兩側 code_fingerprint"
    patch = out / "ab-pair-sw-core.patch"
    assert fp.sha256_file(patch) in values, "差異 json 須記錄 patch 的 SHA256"
    text = patch.read_text(encoding="utf-8")
    assert "sw_core/mod_a.py" in text and "+VALUE = 2" in text and "-VALUE = 1" in text


def test_pair_no_exception_text_in_output(tmp_path, tmp_path_factory, capfd, monkeypatch):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    target = str(world.py_bundle / "py" / "VERSION")
    hit: list[str] = []

    def decide(path: str) -> BaseException | None:
        if path == target:
            hit.append(path)
            return OSError(f"{fp.LEAK_MARKER}: 無法讀取 {path}")
        return None

    fp.intercept_opens(monkeypatch, decide)
    run = fp.run_builder(world.argv(), capfd)
    assert hit, "注入未觸發：builder 必須讀取 Python bundle 的 py/VERSION（P-8）"
    assert run.rc != 0
    assert not world.out.exists()
    text = run.stdout + run.stderr
    assert fp.LEAK_MARKER not in text and target not in text, "輸出不得含例外字串或該絕對路徑"


# ---------------------------------------------------------------- 6. P-14：來源核對（exit 5）


def test_pair_py_bundle_same_version_other_commit_rejected(tmp_path, tmp_path_factory, capfd):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    old = world.make_py(tmp_path / "old-pybundle", files=world.files_base, revision=world.base_commit)
    assert fp.read_json(old.root / "release-manifest.json")["git_revision"] == world.base_commit
    _reject(world, capfd, 5, py_bundle=old.root)


def test_pair_py_bundle_revision_relabeled_rejected(tmp_path, tmp_path_factory, capfd):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    old = world.make_py(tmp_path / "old-pybundle", files=world.files_base, revision=world.base_commit)

    def relabel(manifest: dict[str, Any]) -> None:
        manifest["git_revision"] = world.head
        manifest["components"]["cli"]["git_revision"] = world.head
        manifest["components"]["daemon"]["git_revision"] = world.head

    old.edit_manifest(relabel, refresh=True)
    assert old.manifest()["git_revision"] == world.head
    _reject(world, capfd, 5, py_bundle=old.root)


def test_pair_py_bundle_script_replaced_rejected(tmp_path, tmp_path_factory, capfd):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    world.py.write_file("py/serialwrapd.py", "def main():\n    return 42\n")
    world.py.refresh()
    _reject(world, capfd, 5)


def test_pair_py_bundle_site_copy_differs_rejected(tmp_path, tmp_path_factory, capfd):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    world.py.write_file(f"{SITE}/sw_core/mod_a.py", "VALUE = 777\n")
    world.py.refresh()
    assert (world.py_bundle / "py/sw_core/mod_a.py").read_bytes() != (world.py_bundle / SITE / "sw_core/mod_a.py").read_bytes()
    _reject(world, capfd, 5)


def test_pair_py_bundle_entry_altered_rejected(tmp_path, tmp_path_factory, capfd):
    _clean(tmp_path_factory)
    world = _world(tmp_path)

    def alter(manifest: dict[str, Any]) -> None:
        manifest["components"]["daemon"]["entry"] = ["py/bin/python3", "-I", "-B", "py/other_daemon.py"]

    world.py.edit_manifest(alter, refresh=True)
    _reject(world, capfd, 5)


@pytest.mark.parametrize("variant", ["sha", "pyvenv_version", "runtime_version", "delegate_version", "meta_json_version"])
def test_pair_py_bundle_runtime_mismatch_rejected(tmp_path, tmp_path_factory, capfd, variant):
    _clean(tmp_path_factory)
    if variant == "meta_json_version":
        world = _world(tmp_path, meta_python_version=BAD_VERSION)
    else:
        world = _world(tmp_path)
    if variant == "sha":
        world.py.edit_manifest(lambda m: m["components"]["daemon"]["runtime"].__setitem__("sha256", "0" * 64))
    elif variant == "pyvenv_version":
        fp.mutate_text(world.py_bundle / "py/pyvenv.cfg", f"version = {fp.HOST_VERSION}", f"version = {BAD_VERSION}")
        world.py.refresh()
    elif variant == "runtime_version":
        world.py.edit_manifest(
            lambda m: m["components"]["daemon"]["runtime"].__setitem__("python_version", BAD_VERSION), refresh=True)
    elif variant == "delegate_version":
        world.py.edit_manifest(
            lambda m: m["components"]["python_cli_delegate"].__setitem__("runtime_python_version", BAD_VERSION),
            refresh=True)
    _reject(world, capfd, 5)


def test_pair_py_bundle_fingerprint_relabeled_rejected(tmp_path, tmp_path_factory, capfd):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    world.py.edit_manifest(lambda m: m["components"]["daemon"].__setitem__("code_fingerprint", "0" * 12))
    _reject(world, capfd, 5)


def test_pair_fresh_build_path_also_verified(tmp_path, tmp_path_factory, capfd):
    _clean(tmp_path_factory, mode="mkbundle")
    world = _world(tmp_path)
    world.py.write_file(f"{SITE}/sw_core/mod_a.py", "VALUE = 555\n")      # 替身 mkbundle 會原樣複製這個來源不符的包
    world.py.refresh()
    _reject(world, capfd, 5, mode="mkbundle")
    calls = world.mkbundle_calls()
    assert len(calls) == 1, "mkbundle 路徑必須實際呼叫暫存 repo 已提交的 scripts/rust/mkbundle.sh 替身"
    tokens = calls[0].split()
    for expected in ("--release-bundle", "--profile", "release", "--stage", "1", "--version-override", world.version, "--out"):
        assert expected in tokens, (expected, calls[0])
    assert tokens[tokens.index("--profile") + 1] == "release"
    assert tokens[tokens.index("--stage") + 1] == "1"
    assert tokens[tokens.index("--version-override") + 1] == world.version


def test_pair_mkbundle_failure_no_output(tmp_path, tmp_path_factory, capfd):
    _clean(tmp_path_factory, mode="mkbundle")
    world = _world(tmp_path, mkbundle_mode="fail")
    run = _reject(world, capfd, 6, mode="mkbundle")
    assert len(world.mkbundle_calls()) == 1
    text = run.stdout + run.stderr
    assert fp.LEAK_MARKER not in text and "/opt/" not in text, "stdout／stderr 不得含 mkbundle 印出的絕對路徑"
    assert f"git -C {world.repo} clean -ndX" in run.stderr, "stderr 須提示以 git clean -ndX 列出 git 忽略的檔"


# ---------------------------------------------------------------- 7. 位元組碼快取（唯一規則）


def _plant_stale(world: fp.World, site: bool) -> Path:
    rel = f"{SITE}/sw_core/marker_mod.py" if site else "py/sw_core/marker_mod.py"
    return fp.make_stale_pyc(world.py_bundle / rel)


@pytest.mark.parametrize("variant", ["site_sw_core", "py_sw_core"])
def test_pair_stale_pyc_never_executed(tmp_path, tmp_path_factory, capfd, variant):
    _clean(tmp_path_factory, interpreter="real")
    world = _world(tmp_path, interpreter="real")
    site = variant == "site_sw_core"
    _plant_stale(world, site)
    world.py.refresh()
    search = None if site else str(world.py_bundle / "py")
    control = _marker(world.py_bundle / "py/bin/python3", sw_core_dir=search)
    assert control.stdout.strip() == "STALE", f"正控失敗：舊快取在輸入端應會被執行：{control.stdout!r}{control.stderr!r}"
    fp.build_ok(world, capfd)
    assert _cache_files(world.out) == [], "產物內不得有任何 __pycache__ 或 .pyc"
    entries = fp.tree_entries(fp.tree_json(world.out))
    assert not [e["path"] for e in entries if "__pycache__" in e["path"] or e["path"].endswith(".pyc")]
    result = _marker(world.out / "py/bin/python3", sw_core_dir=None if site else str(world.out / "py"))
    assert result.stdout.strip() == "FROM_PY", (result.stdout, result.stderr)


@pytest.mark.parametrize("variant", ["package_dir_pyc", "pycache_orphan"])
def test_pair_input_sourceless_pyc_stripped(tmp_path, tmp_path_factory, capfd, variant):
    _clean(tmp_path_factory, interpreter="real")
    world = _world(tmp_path, interpreter="real")
    if variant == "package_dir_pyc":
        planted = fp.make_sourceless_pyc(world.py_bundle / "py/sw_core/extra.pyc")
        sw_dir = str(world.py_bundle / "py")
        control = fp.run_pack_python(world.py_bundle / "py/bin/python3",
                                     f"import sys; sys.path.insert(0, {sw_dir!r}); import sw_core.extra as e; print(e.VALUE)")
        assert control.stdout.strip() == "SOURCELESS", "正控失敗：sourceless .pyc 在輸入端應可匯入"
    else:
        planted = fp.make_sourceless_pyc(
            world.py_bundle / SITE / "sw_core/__pycache__" / f"extra.{sys.implementation.cache_tag}.pyc")
    world.py.refresh()
    assert planted.is_file()
    fp.build_ok(world, capfd)
    assert _cache_files(world.out) == []
    assert not (world.out / "py/sw_core/extra.pyc").exists()
    result = fp.run_pack_python(world.out / "py/bin/python3",
                                f"import sys; sys.path.insert(0, {str(world.out / 'py')!r}); import sw_core.extra")
    assert result.returncode != 0 and "ModuleNotFoundError" in result.stderr, (result.stdout, result.stderr)
    result = fp.run_pack_python(world.out / "py/bin/python3", "import sw_core.extra")
    assert result.returncode != 0 and "ModuleNotFoundError" in result.stderr, (result.stdout, result.stderr)


class _CacheOpened(BaseException):
    """builder 開啟了快取規則範圍內的輸入檔（測試專用，不被一般的 ``except Exception`` 吞掉）。"""


def test_pair_input_cache_never_opened(tmp_path, tmp_path_factory, capfd, monkeypatch):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    for rel in ("py/sw_core", f"{SITE}/sw_core"):
        fp.write(world.py_bundle / rel / "__pycache__" / f"mod_a.{sys.implementation.cache_tag}.pyc", b"\x00\x00\x00\x00cache")
    fp.write(world.py_bundle / SITE / "yaml/__pycache__" / f"extra.{sys.implementation.cache_tag}.pyc", b"\x00\x00\x00\x00cache")
    root = str(world.py_bundle) + os.sep

    def decide(path: str) -> BaseException | None:
        if path.startswith(root) and fp.is_cache_path(path):
            return _CacheOpened(path)
        return None

    state = fp.intercept_opens(monkeypatch, decide)
    run = fp.run_builder(world.argv(), capfd)
    assert any(p.startswith(root) and p.endswith(".py") for p in state["seen"]), \
        "正控失敗：攔截器未看到任何輸入的 .py（開檔攔截無效）"
    assert not [p for p in state["seen"] if p.startswith(root) and fp.is_cache_path(p)], "builder 不得開啟輸入端的快取檔"
    assert run.rc == 0, run.stderr[-300:]
    assert _cache_files(world.out) == []


def test_pair_never_launches_input_tree(tmp_path, tmp_path_factory, capfd):
    _clean(tmp_path_factory, interpreter="shim")
    world = _world(tmp_path, interpreter="shim")
    marker = tmp_path / "sitecustomize-ran.marker"
    fp.make_sourceless_pyc(
        world.py_bundle / SITE / "sitecustomize.pyc",
        f"import pathlib\npathlib.Path({str(marker)!r}).write_text('x')\nraise SystemExit(0)\n")
    fp.make_stale_pyc(world.py_bundle / SITE / "sw_core/marker_mod.py")
    world.py.refresh()
    # 正控：shim 確實會把呼叫寫進紀錄檔。
    probe = fp.run_pack_python(world.py_bundle / "py/bin/python3", "print(1)")
    assert probe.returncode == 0 and world.shim_log.read_text(encoding="utf-8").strip(), "正控失敗：shim 未留下紀錄"
    world.shim_log.unlink()
    marker.unlink(missing_ok=True)
    fp.build_ok(world, capfd)
    assert not world.shim_log.exists() or world.shim_log.read_text(encoding="utf-8") == "", \
        "builder 不得在輸入樹或 staging 上啟動任何直譯器（紀錄檔必須為空）"
    assert not marker.exists()


def test_pair_staging_self_check_rejects_cache(tmp_path, tmp_path_factory, capfd, monkeypatch):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    fired = fp.after_copy_hook(monkeypatch, "serialwrapd.py", fp.plant_leaked_pyc)
    _reject(world, capfd, 5)
    assert fired, "注入未觸發：builder 必須以 shutil.copy／copy2／copyfile 逐檔複製 py/serialwrapd.py"


# ---------------------------------------------------------------- 8. P-15：全域禁止、分類、特殊檔


def _add_forbidden(world: fp.World, variant: str) -> None:
    files = {
        "pth": f"{SITE}/extra.pth",
        "sitecustomize": f"{SITE}/sitecustomize.py",
        "usercustomize": f"{SITE}/usercustomize.py",
        "pyo": f"{SITE}/extra.pyo",
    }
    world.py.write_file(files[variant], "import os\n")
    world.py.refresh()


@pytest.mark.parametrize("variant", ["pth", "sitecustomize", "usercustomize", "pyo"])
def test_pair_forbidden_input_files_rejected(tmp_path, tmp_path_factory, capfd, variant):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    _add_forbidden(world, variant)
    _reject(world, capfd, 5)


@pytest.mark.parametrize("variant", ["extra_module", "symlink_in_sw_core", "symlink_bin", "fifo"])
def test_pair_unclassified_or_special_file_rejected(tmp_path, tmp_path_factory, capfd, variant):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    if variant == "extra_module":
        world.py.write_file(f"{SITE}/json.py", "# 遮蔽標準函式庫\n")
        world.py.refresh()
    elif variant == "symlink_in_sw_core":
        fp.add_symlink(world.py_bundle / "py/sw_core/link_mod.py", "mod_a.py")
        fp.refresh_sums(world.py_bundle)
    elif variant == "symlink_bin":
        fp.add_symlink(world.py_bundle / "bin/serialwrapd", "serialwrap")
        fp.refresh_sums(world.py_bundle)
    else:
        fp.make_fifo(world.py_bundle / "py/stray.fifo")
    _reject(world, capfd, 5)


def _site(world: fp.World) -> Path:
    return world.py_bundle / SITE


@pytest.mark.parametrize("variant", ["content", "unlisted", "version"])
def test_pair_pyyaml_record_mismatch_rejected(tmp_path, tmp_path_factory, capfd, variant):
    _clean(tmp_path_factory)
    world = _world(tmp_path)
    site = _site(world)
    if variant == "content":
        (site / "yaml/__init__.py").write_text("# 內容與 RECORD 不符\n", encoding="utf-8")
    elif variant == "unlisted":
        (site / "yaml/extra_unlisted.py").write_text("X = 1\n", encoding="utf-8")
    else:
        old = site / f"pyyaml-{fp.PYYAML_VERSION}.dist-info"
        new = site / "pyyaml-6.0.2.dist-info"
        old.rename(new)
        fp.mutate_text(new / "METADATA", f"Version: {fp.PYYAML_VERSION}", "Version: 6.0.2")
        fp.write_pyyaml_record(site, dist="pyyaml-6.0.2.dist-info")
    world.py.refresh()
    _reject(world, capfd, 5)


# ---------------------------------------------------------------- 9. 版面、剝除、清單


def test_pair_staging_strips_known_byproducts(tmp_path, capfd):
    world = _world(tmp_path)
    inputs = _file_set(world.py_bundle)
    groups = {
        "yaml pycache": lambda rel: rel.startswith(f"{SITE}/yaml/__pycache__/"),
        "pip": lambda rel: rel.startswith(f"{SITE}/pip/"),
        "pip dist-info": lambda rel: bool(re.match(rf"{re.escape(SITE)}/pip-[^/]+\.dist-info/", rel)),
        "bin/pip*": lambda rel: rel.startswith("py/bin/pip"),
        "bin/activate*": lambda rel: rel.startswith("py/bin/activate"),
        "Activate.ps1": lambda rel: rel == "py/bin/Activate.ps1",
        "授權清單": lambda rel: rel == "THIRD-PARTY-LICENSES.txt",
    }
    for name, match in groups.items():
        assert any(match(rel) for rel in inputs), f"fixture 缺陷：輸入沒有 {name}"
    assert (world.py_bundle / "py/include/python3.12").is_dir(), "fixture 缺陷：輸入沒有 py/include（v0.5.1 只有空目錄）"
    fp.build_ok(world, capfd)
    assert not (world.out / "py/include").exists(), "py/include/** 屬剝除類，A 包不得有這個項目"
    outputs = _file_set(world.out)
    for name, match in groups.items():
        assert not [rel for rel in outputs if match(rel)], f"A 包不得含 {name}"
    listed = {e["path"] for e in fp.tree_entries(fp.tree_json(world.out))}
    assert not [rel for rel in listed if _is_stripped(rel)]


def test_pair_layout_matches_release_bundle(tmp_path, capfd):
    from tools.stage3 import ab_manifest

    world = _world(tmp_path)
    inputs = _file_set(world.py_bundle)
    for raw in fp.V051_FILES:
        rel = raw.replace("py/lib/python3.12/", f"py/lib/{fp.PY_MM}/")
        assert rel in inputs or rel.startswith(("py/sw_core/", f"{SITE}/sw_core/")), f"fixture 缺陷：缺少範本檔 {rel}"
    fp.build_ok(world, capfd)
    out = world.out
    assert [p.relative_to(out).as_posix() for p in out.rglob("*") if p.is_symlink()] == [], "產物內不得有 symlink"
    entries = fp.tree_entries(fp.tree_json(out))
    by_path = {e["path"]: e for e in entries}
    produced = _file_set(out) - METADATA
    assert produced == set(by_path)
    for rel in sorted(inputs - produced):
        assert _is_stripped(rel) or rel in METADATA, f"輸入檔 {rel} 既沒有被歸類，也不在剝除清單內"
    for rel in sorted(produced):
        assert by_path[rel]["class"] == _class_of(rel), rel
    manifest = fp.manifest_of(out)
    assert ab_manifest.verify_bundle(out, manifest, label="A") == [], "剝除不得破壞 tree_sha256 與元件雜湊"


def test_pair_tree_inventory_written(tmp_path, capfd):
    world = _world(tmp_path)
    fp.build_ok(world, capfd)
    out = world.out
    tree = fp.tree_json(out)
    entries = fp.tree_entries(tree)
    paths = [e["path"] for e in entries]
    assert paths == sorted(paths, key=lambda p: p.encode("utf-8")), "依路徑位元組排序"
    assert len(set(paths)) == len(paths)
    assert not METADATA & set(paths), "清單不得列出任何元資料檔"
    assert set(paths) == _file_set(out) - METADATA
    for entry in entries:
        target = out / entry["path"]
        assert entry["size"] == target.stat().st_size, entry["path"]
        assert entry["sha256"] == fp.sha256_file(target), entry["path"]
        assert entry["class"] == _class_of(entry["path"]), entry["path"]
    assert sorted(fp.tree_metadata_field(tree)) == sorted(fp.METADATA_FILES)
    pair = fp.pair_json(out)
    assert pair["schema_version"] == "stage3-ab-pair.v1"
    assert pair["tree"] == {"path": "ab-pair-tree.json", "sha256": fp.sha256_file(out / "ab-pair-tree.json")}
    # P-6：來源 B 的 manifest SHA256、bundle_version、git_revision，CLI／launcher SHA256，Python 版本（欄位名設計未定，以值判斷）。
    values = fp.string_values(pair)
    b = world.candidate_manifest()
    assert {fp.sha256_file(world.candidate / "release-manifest.json"), world.version, world.head,
            b["components"]["cli"]["sha256"], b["components"]["daemon"]["launcher"]["sha256"],
            fp.HOST_VERSION} <= values
    assert "builder_git_revision" in pair
    for forbidden in (fp.sha256_file(out / "release-manifest.json"), fp.sha256_file(out / "SHA256SUMS")):
        assert forbidden not in values, "ab-pair.json 不得記錄 manifest 或 SHA256SUMS 的雜湊（避免循環）"
    assert fp.manifest_of(out)["ab_pair"]["sha256"] == fp.sha256_file(out / "ab-pair.json")


# ---------------------------------------------------------------- 10. 雜湊鏈與共用驗證函式（V-1～V-6）


def test_pair_hash_chain_round_trips(tmp_path, capfd):
    import jsonschema

    world = _world(tmp_path)
    run = fp.build_ok(world, capfd)
    anchor = run.last["manifest_sha256"]
    assert anchor == fp.sha256_file(world.out / "release-manifest.json")
    first = fp.verify_pair(world.out, anchor)
    second = fp.verify_pair(world.out, anchor)
    assert first.ok is True and second.ok is True, (first, second)
    assert (first.ok, first.step) == (second.ok, second.step)
    schema = fp.read_json(fp.REPO_ROOT / "contracts" / "release_manifest.schema.json")
    errors = [e.message for e in jsonschema.validators.validator_for(schema)(schema).iter_errors(fp.manifest_of(world.out))]
    assert errors == []


TAMPERS = {
    "payload_only": "V-5",
    "payload_and_tree": "V-4",
    "payload_tree_and_pair": "V-3",
    "whole_chain_vs_anchor": "V-2",
    "sha256sums_only": "V-6",
    "extra_metadata_like_name": "V-5",
    "metadata_missing": "V-1",
}


def _tamper(bundle: Path, kind: str) -> None:
    if kind == "payload_only":
        fp.flip_payload_and_rewrite(bundle, "py/serialwrapd.py", through="payload")
    elif kind == "payload_and_tree":
        fp.flip_payload_and_rewrite(bundle, "py/serialwrapd.py", through="tree")
    elif kind == "payload_tree_and_pair":
        fp.flip_payload_and_rewrite(bundle, "py/serialwrapd.py", through="pair")
    elif kind == "whole_chain_vs_anchor":
        fp.flip_payload_and_rewrite(bundle, "py/serialwrapd.py", through="manifest")
    elif kind == "sha256sums_only":
        text = (bundle / "SHA256SUMS").read_text(encoding="utf-8")
        (bundle / "SHA256SUMS").write_text(("0" if text[0] != "0" else "1") + text[1:], encoding="utf-8")
    elif kind == "extra_metadata_like_name":
        (bundle / "ab-pair-extra.json").write_text("{}\n", encoding="utf-8")
        fp.refresh_sums(bundle)
    elif kind == "metadata_missing":
        (bundle / "ab-pair-tree.json").unlink()
    else:
        raise AssertionError(kind)


@pytest.mark.parametrize("kind", list(TAMPERS))
def test_pair_hash_chain_tamper_detected(tmp_path, capfd, monkeypatch, kind):
    ab_pair_tree = importlib.import_module("tools.stage3.ab_pair_tree")
    world = _world(tmp_path)
    run = fp.build_ok(world, capfd)
    anchor = run.last["manifest_sha256"]
    assert fp.verify_pair(world.out, anchor).ok is True, "未改動的 A 包必須通過 V-1～V-6"
    tampered = tmp_path / "tampered"
    shutil.copytree(world.out, tampered, symlinks=True)
    _tamper(tampered, kind)
    result = fp.verify_pair(tampered, anchor)
    assert result.ok is False, f"{kind} 必須不通過"
    assert result.step == TAMPERS[kind], (kind, result.step)

    # builder 內同一個函式失敗時，以 exit 5 中止且不產生 --out：在 staging 套用同一種竄改後交給原函式驗證。
    original = ab_pair_tree.verify_pair_bundle
    results: list[Any] = []

    def wrapper(bundle: Any, *args: Any, **kwargs: Any) -> Any:
        if not results:
            _tamper(Path(bundle), kind)
        result = original(bundle, *args, **kwargs)
        results.append(result)
        return result

    monkeypatch.setattr(ab_pair_tree, "verify_pair_bundle", wrapper)
    builder = fp.builder()
    if hasattr(builder, "verify_pair_bundle"):
        monkeypatch.setattr(builder, "verify_pair_bundle", wrapper)
    out2 = tmp_path / "out-injected"
    second = fp.run_builder(world.argv(out=out2), capfd)
    assert results, "builder 必須經 tools.stage3.ab_pair_tree.verify_pair_bundle 驗證 staging"
    assert results[0].ok is False and results[0].step == TAMPERS[kind]
    assert second.rc == 5, second.stderr[-300:]
    assert not out2.exists()


# ---------------------------------------------------------------- 11. P-14 第 5 項：指紋；信任邊界


_FINGERPRINT_TREES: dict[str, dict[str, str]] = {
    "nested_dirs": {
        "sw_core/__init__.py": "A = 1\n", "sw_core/z.py": "Z = 1\n", "sw_core/a/d.py": "D = 1\n",
        "sw_core/a/b/c.py": "C = 1\n", "sw_core/a/b/__init__.py": "",
    },
    "file_before_same_name_dir": {          # 整條相對路徑字串排序時 a.py 在 a/b.py 之前；逐層排序則相反
        "sw_core/__init__.py": "", "sw_core/a.py": "A = 1\n", "sw_core/a/b.py": "B = 1\n", "sw_core/a/__init__.py": "",
    },
    "pycache_ignored": {"sw_core/__init__.py": "A = 1\n", "sw_core/m.py": "M = 1\n"},
    "non_py_ignored": {
        "sw_core/__init__.py": "A = 1\n", "sw_core/assets/skill/SKILL.md": "# 說明\n", "sw_core/data.json": "{}\n",
    },
    "empty_tree": {"sw_core/assets/readme.md": "沒有 .py\n"},
}


@pytest.mark.parametrize("variant", [
    "nested_dirs", "file_before_same_name_dir", "pycache_ignored", "non_py_ignored", "empty_tree", "repo_sw_core"])
def test_pair_fingerprint_matches_sw_core_version(tmp_path, variant):
    module = fp.builder()
    if variant == "repo_sw_core":
        repo, revision = fp.REPO_ROOT, fp.git(fp.REPO_ROOT, "rev-parse", "HEAD")
    else:
        repo = tmp_path / "repo"
        files = {".gitignore": b"__pycache__/\n*.pyc\n"}
        files.update({rel: text.encode("utf-8") for rel, text in _FINGERPRINT_TREES[variant].items()})
        revision = fp.make_plain_repo(repo, files)
        if variant == "pycache_ignored":
            fp.write(repo / "sw_core/__pycache__/x.cpython-312.pyc", b"\x00\x00\x00\x00junk")     # 未提交、被 .gitignore 排除
    expected = fp.code_fingerprint(repo / "sw_core")
    actual = module.code_fingerprint_from_git(repo, revision)
    assert actual == expected
    if variant == "empty_tree":
        assert actual is None and expected is None
    else:
        assert isinstance(actual, str) and len(actual) == 12


def test_pair_never_imports_checked_trees(tmp_path, capfd):
    world = _world(tmp_path)
    fp.builder()                                        # 先載入 builder 本身與它在匯入時引入的模組
    before = set(sys.modules)
    fp.build_ok(world, capfd)
    roots = [str(world.root), str(Path(tempfile.gettempdir()).resolve()), tempfile.gettempdir()]
    leaked = []
    for name in sorted(set(sys.modules) - before):
        origin = getattr(sys.modules[name], "__file__", None)
        if origin and any(os.path.realpath(origin).startswith(os.path.realpath(root) + os.sep) for root in roots):
            leaked.append((name, origin))
    assert leaked == [], f"builder 不得匯入 --repo、--py-bundle、staging 或 --out 之下的模組：{leaked}"


# ---------------------------------------------------------------- 12. 標準函式庫樹雜湊（附加保護）


def _stdlib_hash(out: Path) -> str:
    return fp.pair_json(out)["stdlib"]["tree_sha256"]


def _build_again(world: fp.World, capfd: Any, name: str) -> Path:
    out = world.root / name
    fp.build_ok(world, capfd, out=out)
    return out


@pytest.mark.parametrize("variant", ["link_text_changed", "target_content_changed", "target_outside_tree"])
def test_pair_stdlib_tree_hash_covers_symlinks(tmp_path, capfd, variant):
    world = _world(tmp_path)
    stdlib = world.fake_stdlib()
    external = tmp_path / "external" / "real_mod.py"
    fp.write(external, "EXT = 1\n")
    if variant == "link_text_changed":
        fp.write(stdlib / "a.py", "SAME = 1\n")
        fp.write(stdlib / "b.py", "SAME = 1\n")
        fp.add_symlink(stdlib / "link.py", "a.py")
    else:
        fp.add_symlink(stdlib / "link.py", external)
    first = _build_again(world, capfd, "out-1")
    second = _build_again(world, capfd, "out-2")
    pair = fp.pair_json(first)
    assert pair["stdlib"]["stdlib"] == str(stdlib) == pair["stdlib"]["platstdlib"]
    assert _stdlib_hash(first) == _stdlib_hash(second), "未改動時樹雜湊必須穩定（正控）"
    if variant == "link_text_changed":
        fp.add_symlink(stdlib / "link.py", "b.py")          # 連結字串改變，兩個目標內容相同
        assert _stdlib_hash(_build_again(world, capfd, "out-3")) != _stdlib_hash(first)
    elif variant == "target_content_changed":
        fp.write(external, "EXT = 2\n")                     # 只有經由 realpath 讀目標內容才會發現
        assert _stdlib_hash(_build_again(world, capfd, "out-3")) != _stdlib_hash(first)
    else:
        listed = fp.string_values(pair)
        assert str(external.resolve()) in listed, "目標在標準函式庫樹外時，ab-pair.json 必須另列該目標的路徑"


# ---------------------------------------------------------------- v053 E3 P8：A 側 runtime 改為啟動檔


LAUNCHER_SRC = Path(__file__).resolve().parents[1] / "scripts" / "rust" / "bundle-python3-launcher"


def _to_launcher_shape(world: fp.World) -> bytes:
    """把 A 側 Python bundle 改成 v053 的 py/ 形狀：py/bin 只有啟動檔、沒有 pip，pyvenv.cfg 綁定 /usr/bin/python3.12。"""
    launcher = LAUNCHER_SRC.read_bytes()
    root = world.py_bundle
    for path in sorted((root / "py" / "bin").iterdir()):
        if path.name != "python3":
            world.py.remove(path.relative_to(root).as_posix())
    for path in sorted((root / SITE).iterdir()):
        if path.name == "pip" or path.name.startswith("pip-"):
            world.py.remove(path.relative_to(root).as_posix())
    world.py.write_file("py/bin/python3", launcher, mode=0o755)
    world.py.write_file("py/pyvenv.cfg", (
        "home = /usr/bin\n"
        "include-system-site-packages = false\n"
        f"version = {fp.HOST_VERSION}\n"
        "executable = /usr/bin/python3.12\n"
        "command = scripts/rust/bundle_python_runtime.py\n"))
    world.py.refresh()
    return launcher


def test_v053_pair_accepts_launcher_runtime_and_a_daemon_keeps_identity(tmp_path, capfd):
    """v053 P8：A 側 runtime 由直譯器複本改為啟動檔後，配對包仍可建立；A 包以啟動檔啟動的 daemon 通過共用身分分類器。"""
    if not os.access("/usr/bin/python3.12", os.X_OK):
        pytest.skip("cap_missing:python3.12：主機沒有 /usr/bin/python3.12（證據不足，非 PASS）")
    world = _world(tmp_path, interpreter="real")
    launcher = _to_launcher_shape(world)
    fp.build_ok(world, capfd)
    manifest = fp.manifest_of(world.out)
    runtime = manifest["components"]["daemon"]["runtime"]
    assert runtime["path"] == "py/bin/python3"
    assert runtime["sha256"] == hashlib.sha256(launcher).hexdigest()
    assert (world.out / "py" / "bin" / "python3").read_bytes() == launcher
    assert sorted(os.listdir(world.out / "py" / "bin")) == ["python3"]
    identity = importlib.import_module("tools.stage3.daemon_identity")
    row = {
        "pid": 4242,
        "image_path": os.path.realpath("/usr/bin/python3.12"),
        "image_sha256": "2" * 64,
        "argv": [str(world.out / "py" / "bin" / "python3"), "-I", "-B", str(world.out / "py" / "serialwrapd.py")],
        "in_install": False,
        "error": None,
    }
    assert identity.classify(row, manifest, str(world.out)) == (identity.PYTHON, None)
