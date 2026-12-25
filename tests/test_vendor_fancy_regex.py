"""`vendor/fancy-regex` 副本的守門（v053 裁決「執行檔瘦身」R1）。

fancy-regex 0.16.2 在自己的 `Cargo.toml` 固定開啟 regex-automata 的 `dfa`、`hybrid`、`nfa-backtrack`，daemon 與 CLI 都得帶著
用不到的引擎。裁決允許的唯一做法是 crates.io 0.16.2 的完整副本，以 `[patch.crates-io]` 使用，**只准改 `Cargo.toml` 的特徵清單**。

本測試只靠登記在 `vendor/fancy-regex.upstream.json` 的 SHA-256 核對（不依賴本機 cargo registry，CI 也不再下載這個套件）：

* 副本目錄的檔案集合與登記的上游 .crate 完全相同；
* 除 `Cargo.toml` 外逐檔 SHA-256 與上游相同（授權檔 `LICENSE` 在內）；
* `Cargo.toml` 把兩處特徵清單換回上游原文後，位元組必須與上游相同；
* 這兩處的新內容固定（整檔 SHA-256），任何改動都要同步更新登記並接受審閱。
"""
from __future__ import annotations

import hashlib
import json
import re
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "vendor/fancy-regex.upstream.json"
pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

FEATURES_TABLE = re.compile(r"^\[features\]\n.*?(?=^\[)", re.M | re.S)
RA_SECTION = re.compile(r"^\[dependencies\.regex-automata\]\n.*?(?=^\[|\Z)", re.M | re.S)
RA_FEATURES = re.compile(r"^features = \[\n.*?^\]\n", re.M | re.S)


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _manifest() -> dict:
    return json.loads(MANIFEST.read_text(encoding="utf-8"))


def _directory() -> Path:
    return ROOT / _manifest()["directory"]


def _files(directory: Path) -> list[str]:
    return sorted(path.relative_to(directory).as_posix() for path in directory.rglob("*") if path.is_file())


def _spans(text: str) -> tuple[tuple[int, int], tuple[int, int]]:
    """（`[features]` 整段, `[dependencies.regex-automata]` 的 `features = [...]`）在 text 內的位置，前者在後者之前。"""
    table = FEATURES_TABLE.search(text)
    section = RA_SECTION.search(text)
    assert table and section, "Cargo.toml 找不到特徵清單區段"
    array = RA_FEATURES.search(section.group(0))
    assert array, "Cargo.toml 的 regex-automata 相依沒有 features 清單"
    start = section.start() + array.start()
    spans = sorted([table.span(), (start, section.start() + array.end())])
    assert spans[0][1] <= spans[1][0]
    return spans[0], spans[1]


def _swap(text: str, first: str, second: str) -> str:
    """把兩處特徵清單換成 first／second（依在檔案內的先後），其餘位元組不動。"""
    (a0, a1), (b0, b1) = _spans(text)
    return text[:a0] + first + text[a1:b0] + second + text[b1:]


def _restore_upstream(text: str, upstream: dict) -> str:
    """把兩處特徵清單換回上游原文；其餘位元組不動。上游的 `[features]` 在 regex-automata 相依之前。"""
    return _swap(text, upstream["features_table"], upstream["regex_automata_features"])


def test_manifest_identifies_the_pinned_crates_io_release():
    manifest = _manifest()
    assert (manifest["package"], manifest["version"]) == ("fancy-regex", "0.16.2")
    # 與 crates.io 索引、原 Cargo.lock 的 checksum 相同；審閱者可由此獨立取得上游 .crate 比對。
    assert manifest["crate_sha256"] == "998b056554fbe42e03ae0e152895cd1a7e1002aec800fdc6635d20270260c46f"


def test_directory_has_exactly_the_registered_files():
    manifest = _manifest()
    assert _files(_directory()) == sorted(manifest["files"])


def test_every_file_except_cargo_toml_is_byte_identical_to_upstream():
    manifest = _manifest()
    directory = _directory()
    different = [name for name, digest in sorted(manifest["files"].items())
                 if name != "Cargo.toml" and _sha256((directory / name).read_bytes()) != digest]
    assert not different, f"與上游不同（只准改 Cargo.toml）：{different}"


def test_license_files_are_kept():
    manifest = _manifest()
    assert "LICENSE" in manifest["files"] and "AUTHORS" in manifest["files"]
    assert _sha256((_directory() / "LICENSE").read_bytes()) == manifest["files"]["LICENSE"]
    assert b"MIT License" in (_directory() / "LICENSE").read_bytes()


def test_cargo_toml_differs_from_upstream_only_in_the_feature_lists():
    manifest = _manifest()
    text = (_directory() / "Cargo.toml").read_bytes().decode("utf-8")
    assert _sha256(_restore_upstream(text, manifest["upstream_regions"]).encode("utf-8")) == manifest["files"]["Cargo.toml"]


def test_registered_upstream_regions_are_exactly_the_replaced_regions():
    """登記的上游區段原文必須是 `[features]` 與 `[dependencies.regex-automata]` 的 `features = [...]`，而不是整檔的別處。"""
    upstream = _manifest()["upstream_regions"]
    assert upstream["features_table"].startswith("[features]\n") and upstream["features_table"].endswith("\n\n")
    assert upstream["regex_automata_features"].startswith("features = [\n") and upstream["regex_automata_features"].endswith("]\n")
    table = FEATURES_TABLE.match(upstream["features_table"] + "[")  # 後面緊接下一個區段標頭
    assert table and table.group(0) == upstream["features_table"]
    assert RA_FEATURES.fullmatch(upstream["regex_automata_features"])


def test_vendored_cargo_toml_is_pinned():
    manifest = _manifest()
    assert _sha256((_directory() / "Cargo.toml").read_bytes()) == manifest["vendored_cargo_toml_sha256"]


def test_vendored_features_select_the_engines():
    """daemon 以 `hybrid` 開 lazy DFA；其餘預設只剩 PikeVM。完整 DFA、backtrack、onepass 一律不開。"""
    manifest = tomllib.loads((_directory() / "Cargo.toml").read_text(encoding="utf-8"))
    automata = manifest["dependencies"]["regex-automata"]
    assert automata["default-features"] is False
    assert sorted(automata["features"]) == ["alloc", "meta", "syntax"]
    features = manifest["features"]
    assert features["hybrid"] == ["regex-automata/hybrid"]
    assert not {"dfa", "nfa", "nfa-backtrack", "dfa-onepass"} & {item.split("/")[-1] for values in features.values() for item in values}
    # 其餘特徵與上游相同（default／perf／std／track_caller／unicode）。
    assert features["default"] == ["unicode", "perf", "std"]
    assert features["perf"] == ["regex-automata/perf"]


def test_workspace_patches_the_registry_crate_with_the_copy_and_does_not_adopt_it():
    root = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    assert root["patch"]["crates-io"]["fancy-regex"] == {"path": "vendor/fancy-regex"}
    # 放在 workspace 根目錄底下的 path 相依會被自動納入成員（其 dev-dependencies 與上游測試會跟著進來）。
    assert "vendor" in root["workspace"]["exclude"]


def test_cargo_lock_resolves_fancy_regex_to_the_copy():
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    entries = [entry for entry in lock["package"] if entry["name"] == "fancy-regex"]
    assert len(entries) == 1 and entries[0]["version"] == "0.16.2"
    assert "source" not in entries[0] and "checksum" not in entries[0], "仍指向 registry：[patch] 沒有生效"


def test_copy_is_not_text_converted_by_git():
    """Windows checkout 的 autocrlf 會改寫副本內容，SHA-256 核對就會在 Windows 失敗。"""
    attributes = (ROOT / ".gitattributes").read_text(encoding="utf-8")
    assert re.search(r"(?m)^vendor/fancy-regex/\*\*\s+-text\b", attributes)
