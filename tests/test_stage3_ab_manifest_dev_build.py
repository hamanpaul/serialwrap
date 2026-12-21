"""Stage 3 T16-a1：T3 拒收 dev 建置的 Stage 3 候選 B（T-22，依 D11(b)）。

design-5b3-t16a §4 T16A-3 末段與 §12 D11(b)：``mkbundle.sh --dev --stage 3`` 的 release manifest 另帶
``dev_build: true``，release 建置不帶此鍵；``contracts/release_manifest.schema.json`` 定義這個選填鍵；
``tools/stage3/ab_manifest.py`` 在 Stage 3 拒收帶 ``dev_build`` 的 B，A 側不受影響。

本檔獨立於 ``tests/test_stage3_ab_manifest.py``（該檔由 5B-3 修改，design §12 檔案重疊說明）。
"""

from __future__ import annotations

import copy
import json
from pathlib import Path

import jsonschema
import pytest

import stage3_fakes as fakes
from tools.stage3 import ab_manifest
from tools.stage3.reason_codes import HarnessError

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

REPO_ROOT = Path(__file__).resolve().parents[1]
RELEASE_SCHEMA_PATH = REPO_ROOT / "contracts" / "release_manifest.schema.json"


@pytest.fixture(autouse=True)
def _pin_seed_source_for_fake_repositories(monkeypatch):
    """讓 T1 在記憶體假 repo 中讀到已釘定的公開種子 blob（同 tests/test_stage3_ab_manifest.py）。"""
    from tools.stage3 import required_cases

    monkeypatch.setattr(
        required_cases,
        "_git_show",
        lambda root, revision, repo_path: fakes._seed_source_reader(root, revision, repo_path),
    )


def _write_json(path: Path, value: object) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    return path


def _read_json(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def _install_test_schemas(root: Path) -> None:
    """將本 checkout 的 schema 複製到隔離 repo，模擬受控版本檔。"""
    source_root = Path(__file__).resolve().parent / "acceptance"
    for name in ("ab_manifest.schema.json", "stage3_trusted_pair_map.schema.json"):
        target = root / "tests" / "acceptance" / name
        if not target.exists():
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes((source_root / name).read_bytes())


def _load(path: Path):
    root = Path(path).parent
    _install_test_schemas(root)
    return ab_manifest.load_manifest(path, repo_root=root, trusted_pair_map=None)


def _rewrite_candidate_release_manifest(root: Path, ab_path: Path, *, dev_build: bool) -> tuple[dict, dict]:
    """改寫 B 的 release manifest，並重算所有綁定它的摘要。

    兩個參數列走同一條改寫路徑：重寫 B 的 ``release-manifest.json``、重建 RC archive，
    更新 run context 的 ``archive_sha256``／``artifact_id`` 與 A/B manifest 內兩個 FrozenFile 的
    sha256。``dev_build=False`` 的列只重寫、不加鍵，證明這條路徑本身不會造成拒收。
    回傳 (A 的 release manifest, B 的 release manifest)。
    """
    doc = _read_json(ab_path)
    baseline_side, candidate_side = doc["sides"]
    baseline_release = _read_json(root / baseline_side["release_manifest"]["path"])
    candidate_bundle = root / candidate_side["bundle_dir"]
    candidate_manifest_path = root / candidate_side["release_manifest"]["path"]
    candidate_release = _read_json(candidate_manifest_path)
    if dev_build:
        candidate_release["dev_build"] = True
    _write_json(candidate_manifest_path, candidate_release)
    candidate_side["release_manifest"]["sha256"] = fakes.sha256_file(candidate_manifest_path)

    archive = fakes.rc_archive(candidate_bundle)
    context_path = root / doc["candidate_context"]["path"]
    context = _read_json(context_path)
    context["archive_sha256"] = fakes.sha256_file(archive)
    context["artifact_id"] = fakes.sha256_file(candidate_manifest_path)
    _write_json(context_path, context)
    doc["candidate_context"]["sha256"] = fakes.sha256_file(context_path)
    _write_json(ab_path, doc)
    return baseline_release, candidate_release


@pytest.mark.parametrize("variant", ["dev", "release"])
def test_stage3_dev_build_rejected_as_candidate(tmp_path, variant):
    ab_path = fakes.write_ab_manifest(tmp_path, stage="3")
    baseline_before = _read_json(tmp_path / _read_json(ab_path)["sides"][0]["release_manifest"]["path"])
    baseline, candidate = _rewrite_candidate_release_manifest(
        tmp_path, ab_path, dev_build=(variant == "dev"),
    )
    # A 側不受影響：A 的 release manifest 原樣保留，不帶 dev_build。
    assert baseline == baseline_before
    assert "dev_build" not in baseline
    assert candidate["stage"] == "3"
    assert candidate["retirement"] == {"python_daemon": "removed"}

    if variant == "release":
        assert "dev_build" not in candidate
        manifest = _load(ab_path)
        assert manifest.sides[1].manifest_doc.get("dev_build") is None
        assert manifest.sides[0].manifest_doc.get("dev_build") is None
        assert manifest.sides[0].manifest_doc["stage"] == baseline["stage"] == "2.4"
        return

    assert candidate["dev_build"] is True
    with pytest.raises(HarnessError) as caught:
        _load(ab_path)
    assert caught.value.code == "HARNESS_MANIFEST_INVALID"

    # D11(b)：schema 定義 dev_build 為選填鍵；帶 dev_build 的 B 本身仍是合法的 release manifest，
    # 拒收來自 T3 的候選規則而非 schema。
    schema = json.loads(RELEASE_SCHEMA_PATH.read_text(encoding="utf-8"))
    assert "dev_build" in schema["properties"], "release manifest schema 必須定義 dev_build"
    assert "dev_build" not in schema.get("required", []), "dev_build 必須是選填鍵"
    validator = jsonschema.Draft202012Validator(schema)
    assert list(validator.iter_errors(candidate)) == [], "帶 dev_build:true 的 Stage 3 B 必須通過 schema"
    malformed = copy.deepcopy(candidate)
    malformed["dev_build"] = "yes"
    assert list(validator.iter_errors(malformed)) != [], "dev_build 必須是布林值"
