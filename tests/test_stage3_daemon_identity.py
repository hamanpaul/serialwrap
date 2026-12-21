"""Stage 3 D-PR0：A 側身分基礎（共用分類器與量測 argv）的紅燈測試。

出處：Stage 3 機制設計 r5 §3 情況表 T-33、T-33a、T-34、T-39a；規則見 §2.③ ID-1（量測列加 argv、不升
``deployed-content.v1``）、ID-2（共用分類器、``live_daemon`` 的 ``proc_root``）與 ID-2a（Stage 3 退役形狀與邊界）。

ID-2a（r5）：真實 Stage 3 退役 B 的 manifest 依 ``contracts/release_manifest.schema.json`` 的 stage ``"3"`` 分支沒有
``entry``、``runtime``、``package``，只有 launcher；T-33 的 ``b_retired`` 與 T-33a 用契約 schema 驗證過的 manifest 證明
分類器認得這個形狀，也證明從非退役 manifest 到不了 rust。

被測物（本輪都尚不存在，測試各自在函式內取用，所以每個節點各自失敗、不會讓整個檔收集失敗）：

- ``tools.stage3.daemon_identity.classify(measurement, manifest, bundle_root)``，回傳 ``(implementation, reason)``；
- ``realhw.deployed_content.live_daemon(pid, install, *, proc_root=None)`` 量測列新增 ``argv``。

介面假設（設計只寫「輸入是一筆 live 量測、本側 release manifest 與 bundle 根目錄」，未寫死簽章）：

- ``measurement``：``live_daemon()`` 回傳的列（``image_path``、``image_sha256``、``argv``、``in_install``、``error``，另有 ``pid``）；
- ``manifest``：已解析成 dict 的本側 release manifest（不是路徑）；
- ``bundle_root``：``pathlib.Path``；
- ``implementation`` 為字串 ``"python"``／``"rust"`` 或 ``None``；``reason`` 為字串代碼（``str`` 列舉亦相容），
  分類成功時為 ``None``。
"""
from __future__ import annotations

import copy
import hashlib
import importlib
import json
import os
import pathlib
import subprocess
import sys
import time
from typing import Any

import jsonschema
import pytest

import stage3_fakes as fakes

REPO_ROOT = pathlib.Path(__file__).resolve().parents[1]
SCHEMA_PATH = REPO_ROOT / "contracts" / "release_manifest.schema.json"

# 分類器與量測函式都尚未實作：一律在測試函式內取用，缺功能時由該測試自己失敗。


def _classify(measurement: Any, manifest: Any, bundle_root: pathlib.Path) -> tuple[Any, Any]:
    module = importlib.import_module("tools.stage3.daemon_identity")
    result = module.classify(measurement, manifest, bundle_root)
    assert isinstance(result, tuple) and len(result) == 2, f"classify 必須回傳 (implementation, reason)：{result!r}"
    return result


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


# ---------------------------------------------------------------- T-33：合成的 A、B 兩包

# A、B 兩包的 launcher、runtime、腳本位元組刻意完全相同：SHA 相同，只有 realpath 與 argv 能分出是哪一包（發現 5）。
LAUNCHER_BYTES = "#!/bin/sh\n# 兩包共用的 launcher 位元組\n".encode("utf-8")
RUNTIME_BYTES = b"\x7fELF-shared-runtime\n"
SCRIPT_BYTES = "# 兩包共用的 serialwrapd 腳本\n".encode("utf-8")
LAUNCHER_SHA = _sha256_bytes(LAUNCHER_BYTES)
RUNTIME_SHA = _sha256_bytes(RUNTIME_BYTES)

LAUNCHER_REL = "bin/serialwrapd"
RUNTIME_REL = "py/bin/python3"
SCRIPT_REL = "py/serialwrapd.py"

A_ENTRY = [RUNTIME_REL, "-I", "-B", SCRIPT_REL]   # A 包：entry[0] 指向 runtime
B_ENTRY = [LAUNCHER_REL]                          # B 包：entry[0] 指向 launcher


def _real(path: pathlib.Path) -> pathlib.Path:
    return pathlib.Path(os.path.realpath(path))


def _write_pack(root: pathlib.Path, *, implementation: str, entry: list[str]) -> tuple[dict[str, Any], pathlib.Path]:
    """寫出一個合成 bundle（Stage 1／2 形狀，帶 runtime），回傳 (release manifest 的 dict, 已解析的 bundle 根目錄)。"""
    root.mkdir(parents=True, exist_ok=True)
    (root / "bin").mkdir(exist_ok=True)
    (root / LAUNCHER_REL).write_bytes(LAUNCHER_BYTES)
    (root / "py" / "bin").mkdir(parents=True, exist_ok=True)
    (root / RUNTIME_REL).write_bytes(RUNTIME_BYTES)
    (root / SCRIPT_REL).write_bytes(SCRIPT_BYTES)
    daemon: dict[str, Any] = {
        "implementation": implementation,
        "entry": list(entry),
        "launcher": {"path": LAUNCHER_REL, "sha256": LAUNCHER_SHA},
        "runtime": {"path": RUNTIME_REL, "python_version": "3.12.0", "sha256": RUNTIME_SHA},
    }
    return {"components": {"daemon": daemon}}, _real(root)


def _measurement(
    image: pathlib.Path | None,
    argv: list[str] | None,
    *,
    in_install: bool = True,
    error: str | None = None,
) -> dict[str, Any]:
    """與 ``live_daemon()`` 同形的一筆量測；SHA 取自 image 的實際位元組。"""
    return {
        "pid": 4242,
        "image_path": str(image) if image is not None else None,
        "image_sha256": _sha256_bytes(image.read_bytes()) if image is not None and image.is_file() else None,
        "argv": argv,
        "in_install": in_install,
        "error": error,
    }


# ---------------------------------------------------------------- 契約 schema 守門與真實退役形狀（ID-2a）


def _contract_errors(manifest: Any) -> list[str]:
    """以 ``contracts/release_manifest.schema.json`` 驗證 manifest，回傳排序後的錯誤訊息；空串列代表契約允許此形狀。"""
    schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))
    jsonschema.Draft202012Validator.check_schema(schema)
    return sorted(error.message for error in jsonschema.Draft202012Validator(schema).iter_errors(manifest))


def _assert_contract_valid(manifest: Any, label: str) -> None:
    errors = _contract_errors(manifest)
    assert not errors, f"{label}：manifest 必須通過契約 schema，卻有 {len(errors)} 個錯誤：{errors[:3]}"


def _assert_contract_invalid(manifest: Any, label: str) -> None:
    assert _contract_errors(manifest), f"{label}：manifest 必須被契約 schema 拒收（證明是契約不允許的形狀），卻驗證通過"


def _contract_pack(root: pathlib.Path, *, stage: str) -> tuple[dict[str, Any], pathlib.Path]:
    """以 ``stage3_fakes.make_bundle`` 建出契約允許的 bundle，回傳 (release manifest, 已解析的 bundle 根目錄)。

    ``stage="3"`` 為真實的 Stage 3 退役形狀（有 ``retirement``，daemon 只有 implementation、version、git_revision、
    launcher）；``stage="2"`` 為 Stage 1／2 形狀（帶 ``entry``、``runtime``、``package``，entry 指向 launcher）。
    建出後立即驗證契約 schema，所以之後各向量都是從「契約允許的形狀」只改一處衍生而來。
    """
    bundle = fakes.make_bundle(root, stage=stage)
    manifest = json.loads((bundle / "release-manifest.json").read_text(encoding="utf-8"))
    _assert_contract_valid(manifest, f"make_bundle(stage={stage!r})")
    return manifest, _real(bundle)


def _derive(base: dict[str, Any], mutate: Any) -> dict[str, Any]:
    """深拷貝後只改一處（``mutate`` 就地修改拷貝）；``base`` 在 ``_contract_pack`` 已驗證為契約允許。"""
    derived = copy.deepcopy(base)
    mutate(derived)
    return derived


def _launcher_of(manifest: dict[str, Any], root: pathlib.Path) -> pathlib.Path:
    return _real(root / manifest["components"]["daemon"]["launcher"]["path"])


T33_CASES = [
    "a_runtime_entry",
    "a_launcher",
    "a_runtime_foreign_script",
    "a_outside_install",
    "a_error",
    "b_launcher",
    "b_runtime",
    "b_retired",
]

# (implementation, reason)：只有 a_runtime_entry 判 python，b_launcher 與 b_retired 判 rust，
# 其餘一律 None；reason 依 ID-2 的固定順序取第一個不成立的檢查。
T33_EXPECTED: dict[str, tuple[str | None, str | None]] = {
    "a_runtime_entry": ("python", None),
    "a_launcher": (None, "image_not_entry"),
    "a_runtime_foreign_script": (None, "argv_not_entry"),
    "a_outside_install": (None, "not_in_install"),
    "a_error": (None, "measure_error"),
    "b_launcher": ("rust", None),
    "b_runtime": (None, "image_not_entry"),
    "b_retired": ("rust", None),
}


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("case", T33_CASES)
def test_classify(tmp_path: pathlib.Path, case: str) -> None:
    """T-33：合成量測與 manifest，A、B 兩包 SHA 相同；分類器只依 entry 指向的元件、realpath 與 argv 判定。"""
    a_manifest, a_root = _write_pack(tmp_path / "pack-a", implementation="python", entry=A_ENTRY)
    b_manifest, b_root = _write_pack(tmp_path / "pack-b", implementation="rust", entry=B_ENTRY)
    # 前提自檢：兩包各檔位元組相同（SHA 相同）、位置不同；只比 SHA 分不出是哪一包
    assert a_root != b_root
    for rel in (LAUNCHER_REL, RUNTIME_REL, SCRIPT_REL):
        assert (a_root / rel).read_bytes() == (b_root / rel).read_bytes()

    if case == "a_runtime_entry":
        manifest, root = a_manifest, a_root
        measurement = _measurement(
            _real(a_root / RUNTIME_REL), [str(a_root / RUNTIME_REL), "-I", "-B", str(_real(a_root / SCRIPT_REL))]
        )
    elif case == "a_launcher":
        # 行程是 launcher 本身，不是 entry[0] 所指的 runtime；A 的 entry 不改
        manifest, root = a_manifest, a_root
        measurement = _measurement(_real(a_root / LAUNCHER_REL), [str(a_root / LAUNCHER_REL)])
    elif case == "a_runtime_foreign_script":
        # image 是 A 的 runtime 且 SHA 相符，但直譯器跑的是 A 包外的腳本
        manifest, root = a_manifest, a_root
        foreign = tmp_path / "foreign" / "serialwrapd.py"
        foreign.parent.mkdir(parents=True)
        foreign.write_bytes(SCRIPT_BYTES)
        measurement = _measurement(
            _real(a_root / RUNTIME_REL), [str(a_root / RUNTIME_REL), "-I", "-B", str(_real(foreign))]
        )
    elif case == "a_outside_install":
        # in_install 為假；image 也不是 entry 所指的元件，驗證 not_in_install 先於 image_not_entry
        manifest, root = a_manifest, a_root
        outside = tmp_path / "outside" / "python3"
        outside.parent.mkdir(parents=True)
        outside.write_bytes(RUNTIME_BYTES)
        measurement = _measurement(
            _real(outside), [str(outside), "-I", "-B", str(_real(a_root / SCRIPT_REL))], in_install=False
        )
    elif case == "a_error":
        # 量測失敗（live_daemon 的 image_unavailable 形狀：image 為 None、in_install 為假）；measure_error 先於 not_in_install
        manifest, root = a_manifest, a_root
        measurement = _measurement(None, None, in_install=False, error="image_unavailable")
    elif case == "b_launcher":
        manifest, root = b_manifest, b_root
        measurement = _measurement(_real(b_root / LAUNCHER_REL), [str(b_root / LAUNCHER_REL)])
    elif case == "b_runtime":
        # B 的 entry[0] 指向 launcher；行程是 B 包的 runtime（SHA 與 A 的 runtime 相同）→ 不是 entry 所指的元件
        manifest, root = b_manifest, b_root
        measurement = _measurement(
            _real(b_root / RUNTIME_REL), [str(b_root / RUNTIME_REL), "-I", "-B", str(_real(b_root / SCRIPT_REL))]
        )
    else:
        assert case == "b_retired"
        # 真實 Stage 3 退役形狀：契約 schema 的 stage "3" 分支，daemon 沒有 entry、runtime、package，只有 launcher
        manifest, root = _contract_pack(tmp_path / "pack-b-retired", stage="3")
        daemon = manifest["components"]["daemon"]
        assert set(daemon) == {"implementation", "version", "git_revision", "launcher"}
        assert manifest["stage"] == "3" and manifest["retirement"] == {"python_daemon": "removed"}
        launcher = _launcher_of(manifest, root)
        measurement = _measurement(launcher, [str(launcher)])
        # 退役形狀走 rust 分支，不讀 argv：缺漏、空串列、不相符都不影響結果
        for argv in (None, [], [str(tmp_path / "elsewhere" / "other")]):
            assert _classify(_measurement(launcher, argv), manifest, root) == ("rust", None), f"argv={argv!r}"

    implementation, reason = _classify(measurement, manifest, root)
    expected_impl, expected_reason = T33_EXPECTED[case]
    assert (implementation, reason) == (expected_impl, expected_reason), case


# ---------------------------------------------------------------- T-33a：ID-2a 退役形狀與邊界

T33A_CASES = [
    "b_retired_sha_mismatch",
    "b_retired_cli_image",
    "b_retired_measure_error",
    "retired_with_entry",
    "retired_with_runtime",
    "retired_marker_missing",
    "no_entry_not_retired",
    "entry_hits_both",
    "manifest_malformed",
    "declared_sha_missing",
    "argv_empty",
]

# 全部 implementation 為 None；reason 依 ID-2 的固定順序（ID-2a 的四個較嚴邊界與退役形狀的判別都落在這裡）
T33A_EXPECTED_REASON = {
    "b_retired_sha_mismatch": "sha_mismatch",
    "b_retired_cli_image": "image_not_entry",
    "b_retired_measure_error": "measure_error",
    "retired_with_entry": "entry_unrecognized",
    "retired_with_runtime": "entry_unrecognized",
    "retired_marker_missing": "entry_unrecognized",
    "no_entry_not_retired": "entry_unrecognized",
    "entry_hits_both": "entry_unrecognized",
    "manifest_malformed": "entry_unrecognized",
    "declared_sha_missing": "sha_mismatch",
    "argv_empty": "argv_missing",
}

# schema 守門：這些列的 manifest 必須通過契約 schema（證明向量是契約允許的形狀）
T33A_SCHEMA_VALID = frozenset({"b_retired_sha_mismatch", "b_retired_cli_image", "b_retired_measure_error"})
# 這些列的 manifest 必須被契約 schema 拒收（證明它們是契約不允許的形狀，分類器仍 fail-closed）
T33A_SCHEMA_INVALID = frozenset({"retired_with_entry", "retired_with_runtime", "no_entry_not_retired"})

# 一個向量：(標籤, manifest, 量測, bundle 根目錄)
Vector = tuple[str, Any, dict[str, Any], pathlib.Path]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("case", T33A_CASES)
def test_classify_retired_and_edges(tmp_path: pathlib.Path, case: str) -> None:
    """T-33a：真實 Stage 3 退役形狀的量測分類，以及 ID-2a 寫定的 fail-closed 邊界。

    退役形狀的 manifest 與所有「必須被契約拒收」的 manifest 都經 ``contracts/release_manifest.schema.json`` 驗證：
    每個 manifest 都是從契約允許的 base 只改一處衍生而來。凡預期 ``entry_unrecognized`` 的列，量測都給「launcher 的
    realpath、SHA 相符」，也就是若分類器誤把該 manifest 當成可走 rust，結果會是 ``("rust", None)``。
    """
    retired, root = _contract_pack(tmp_path / "retired", stage="3")
    launcher = _launcher_of(retired, root)
    at_launcher = _measurement(launcher, [str(launcher)])
    vectors: list[Vector] = []

    if case == "b_retired_sha_mismatch":
        # manifest 不動，只改寫 launcher 位元組：路徑相符、實測 SHA 與宣告不符
        launcher.write_bytes(launcher.read_bytes() + "# 位元組與宣告不同\n".encode("utf-8"))
        vectors.append(("launcher_bytes_changed", retired, _measurement(launcher, [str(launcher)]), root))
    elif case == "b_retired_cli_image":
        # 行程是同一包的 CLI（in_install 為真、無 error），不是 launcher
        cli = _real(root / retired["components"]["cli"]["path"])
        vectors.append(("cli_image", retired, _measurement(cli, [str(cli)]), root))
    elif case == "b_retired_measure_error":
        vectors.append(("measure_error", retired, _measurement(None, None, in_install=False, error="image_unavailable"), root))
    elif case == "retired_with_entry":
        # 有退役標記卻帶 entry：即使 entry[0] 指向 launcher（舊規則會判 rust），或 entry 為空串列（鍵存在即算帶 entry）
        for label, entry in (("entry_to_launcher", [retired["components"]["daemon"]["launcher"]["path"]]), ("entry_empty", [])):
            vectors.append((label, _derive(retired, lambda m, e=entry: m["components"]["daemon"].__setitem__("entry", e)), at_launcher, root))
    elif case == "retired_with_runtime":
        runtime = {"path": RUNTIME_REL, "python_version": "3.12.0", "sha256": RUNTIME_SHA}
        for label, value in (("runtime_full", runtime), ("runtime_empty", {})):
            vectors.append((label, _derive(retired, lambda m, v=value: m["components"]["daemon"].__setitem__("runtime", v)), at_launcher, root))
    elif case == "retired_marker_missing":
        # 退役判別缺一不可：標記缺漏、值不對、不是物件、stage 不是字串 "3"（含帶標記但 stage 為 "2"）
        vectors += [
            ("retirement_absent", _derive(retired, lambda m: m.pop("retirement")), at_launcher, root),
            ("retirement_value_wrong", _derive(retired, lambda m: m.__setitem__("retirement", {"python_daemon": "kept"})), at_launcher, root),
            ("retirement_not_object", _derive(retired, lambda m: m.__setitem__("retirement", "removed")), at_launcher, root),
            ("stage_is_2_with_marker", _derive(retired, lambda m: m.__setitem__("stage", "2")), at_launcher, root),
            ("stage_is_int_3", _derive(retired, lambda m: m.__setitem__("stage", 3)), at_launcher, root),
        ]
    elif case == "no_entry_not_retired":
        # 非退役 manifest（Stage 2 形狀）拿掉 entry：包含最像退役形狀的一種（連 runtime、package 也拿掉，只剩 launcher）
        stage2, root2 = _contract_pack(tmp_path / "stage2", stage="2")
        launcher2 = _launcher_of(stage2, root2)
        at_launcher2 = _measurement(launcher2, [str(launcher2)])
        # 前提自檢：未拿掉 entry 前，同一筆量測在 ID-2 下就是 rust，所以下面的 entry_unrecognized 只來自「沒有 entry」
        assert _classify(at_launcher2, stage2, root2) == ("rust", None)

        def lookalike(m: dict[str, Any]) -> None:
            for key in ("entry", "runtime", "package"):
                m["components"]["daemon"].pop(key)
            m["components"].pop("python_cli_delegate")

        vectors += [
            ("stage2_entry_removed", _derive(stage2, lambda m: m["components"]["daemon"].pop("entry")), at_launcher2, root2),
            ("stage2_launcher_only", _derive(stage2, lookalike), at_launcher2, root2),
        ]
    elif case == "entry_hits_both":
        # entry[0] 同時指向 runtime 與 launcher（同一檔的兩種寫法）：不得挑其中一個分支
        stage2, root2 = _contract_pack(tmp_path / "stage2", stage="2")
        daemon2 = stage2["components"]["daemon"]
        launcher_rel = daemon2["launcher"]["path"]
        launcher_sha = daemon2["launcher"]["sha256"]
        at_launcher2 = _measurement(_launcher_of(stage2, root2), [str(root2 / launcher_rel)])
        for label, runtime_rel in (("same_path", launcher_rel), ("dotdot_spelling", f"bin/../{launcher_rel}")):
            runtime = {"path": runtime_rel, "python_version": "3.12.0", "sha256": launcher_sha}
            vectors.append((label, _derive(stage2, lambda m, r=runtime: m["components"]["daemon"].__setitem__("runtime", r)), at_launcher2, root2))
    elif case == "manifest_malformed":
        stage2, root2 = _contract_pack(tmp_path / "stage2", stage="2")
        at_launcher2 = _measurement(_launcher_of(stage2, root2), [str(_launcher_of(stage2, root2))])
        launcher_rel = stage2["components"]["daemon"]["launcher"]["path"]

        def set_daemon(key: str, value: Any) -> Any:
            return lambda m: m["components"]["daemon"].__setitem__(key, value)

        for label, manifest in (
            ("manifest_none", None),
            ("manifest_list", []),
            ("manifest_empty", {}),
            ("components_list", {"components": []}),
            ("daemon_list", {"components": {"daemon": []}}),
            ("entry_string", _derive(stage2, set_daemon("entry", launcher_rel))),
            ("entry_empty_list", _derive(stage2, set_daemon("entry", []))),
            ("entry_non_str_item", _derive(stage2, set_daemon("entry", [launcher_rel, 1]))),
            ("launcher_removed", _derive(stage2, lambda m: m["components"]["daemon"].pop("launcher"))),
        ):
            vectors.append((label, manifest, at_launcher2, root2))
        # 退役形狀的 launcher 欄位不合（缺漏、不是物件、path 為空或不是字串）→ entry_unrecognized
        for label, bad in (("retired_launcher_removed", None), ("retired_launcher_not_object", "bin/serialwrapd"),
                           ("retired_launcher_path_empty", {"path": "", "sha256": "0" * 64}),
                           ("retired_launcher_path_int", {"path": 1, "sha256": "0" * 64})):
            def mutate(m: dict[str, Any], b: Any = bad) -> None:
                if b is None:
                    m["components"]["daemon"].pop("launcher")
                else:
                    m["components"]["daemon"]["launcher"] = b

            vectors.append((label, _derive(retired, mutate), at_launcher, root))
    elif case == "declared_sha_missing":
        # 宣告的 SHA 缺漏（或不是字串）一律 sha_mismatch，不是 entry_unrecognized：退役、Stage 2 rust、python 三條路徑都要
        for label, value in (("retired_launcher_sha_removed", ...), ("retired_launcher_sha_null", None)):
            def mutate_launcher(m: dict[str, Any], v: Any = value) -> None:
                if v is ...:
                    m["components"]["daemon"]["launcher"].pop("sha256")
                else:
                    m["components"]["daemon"]["launcher"]["sha256"] = v

            vectors.append((label, _derive(retired, mutate_launcher), at_launcher, root))
        stage2, root2 = _contract_pack(tmp_path / "stage2", stage="2")
        launcher2 = _launcher_of(stage2, root2)
        vectors.append((
            "stage2_launcher_sha_removed",
            _derive(stage2, lambda m: m["components"]["daemon"]["launcher"].pop("sha256")),
            _measurement(launcher2, [str(launcher2)]),
            root2,
        ))
        a_manifest, a_root = _write_pack(tmp_path / "pack-a", implementation="python", entry=A_ENTRY)
        a_measurement = _measurement(
            _real(a_root / RUNTIME_REL), [str(a_root / RUNTIME_REL), "-I", "-B", str(_real(a_root / SCRIPT_REL))]
        )
        assert _classify(a_measurement, a_manifest, a_root) == ("python", None), "前提自檢：未缺 SHA 時 A 為 python"
        vectors.append((
            "python_runtime_sha_removed",
            _derive(a_manifest, lambda m: m["components"]["daemon"]["runtime"].pop("sha256")),
            a_measurement,
            a_root,
        ))
    else:
        assert case == "argv_empty"
        # python 分支：image、SHA 都相符，但 argv 為空串列（或 null）→ argv_missing，不得放行
        a_manifest, a_root = _write_pack(tmp_path / "pack-a", implementation="python", entry=A_ENTRY)
        runtime_image = _real(a_root / RUNTIME_REL)
        good_argv = [str(a_root / RUNTIME_REL), "-I", "-B", str(_real(a_root / SCRIPT_REL))]
        assert _classify(_measurement(runtime_image, good_argv), a_manifest, a_root) == ("python", None), "前提自檢"
        for label, argv in (("argv_empty_list", []), ("argv_null", None)):
            vectors.append((label, a_manifest, _measurement(runtime_image, argv), a_root))

    assert vectors, case
    for label, manifest, measurement, bundle_root in vectors:
        if case in T33A_SCHEMA_VALID:
            _assert_contract_valid(manifest, f"{case}/{label}")
        if case in T33A_SCHEMA_INVALID:
            _assert_contract_invalid(manifest, f"{case}/{label}")
        assert _classify(measurement, manifest, bundle_root) == (None, T33A_EXPECTED_REASON[case]), f"{case}/{label}"


class _BytesPathLike:
    """``__fspath__`` 回傳 bytes 的路徑物件：``os.fspath`` 會原樣交回 bytes。"""

    def __init__(self, path: bytes) -> None:
        self._path = path

    def __fspath__(self) -> bytes:
        return self._path


T33B_CASES = ["bytes_root", "bytes_pathlike_root", "non_path_root"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("case", T33B_CASES)
def test_classify_bundle_root_must_be_text_path(tmp_path: pathlib.Path, case: str) -> None:
    """T-33b：bundle 根目錄只接受字串路徑；bytes 或無法形成字串路徑的形狀一律 ``entry_unrecognized``，不拋例外。

    ``classify`` 宣稱對不合法輸入 fail-closed、不拋例外。bytes 路徑經 ``os.fspath`` 仍是 bytes，之後與 manifest 的
    字串 ``path`` 以 ``os.path.join`` 混用會拋 ``TypeError``。量測給「launcher 的 realpath、SHA 相符」：若分類器
    誤把 bytes 根目錄當成可用，結果會是 ``("rust", None)``。
    """
    retired, root = _contract_pack(tmp_path / "retired", stage="3")
    launcher = _launcher_of(retired, root)
    at_launcher = _measurement(launcher, [str(launcher)])
    # 前提自檢：同一 manifest 與量測，以字串路徑當根目錄時判 rust，所以下面的結果只來自根目錄的型別
    assert _classify(at_launcher, retired, root) == ("rust", None)
    bundle_root: Any = {
        "bytes_root": os.fsencode(str(root)),
        "bytes_pathlike_root": _BytesPathLike(os.fsencode(str(root))),
        "non_path_root": 42,
    }[case]
    assert _classify(at_launcher, retired, bundle_root) == (None, "entry_unrecognized"), case


# ---------------------------------------------------------------- T-34：量測列含 argv

# 已知 argv：含空白、非 ASCII 與中段空字串，確保 /proc/<pid>/cmdline 的逐項還原不被截斷或濾掉
KNOWN_TAIL = ["含 空白 的參數", "", "--marker=dpr0"]
READY_DEADLINE_S = 30.0

CHILD_SCRIPT = (
    "import os, sys\n"
    "ready = sys.argv[1]\n"
    "tmp = ready + '.tmp'\n"
    "with open(tmp, 'w') as handle:\n"
    "    handle.write(str(os.getpid()))\n"
    "os.replace(tmp, ready)\n"
    "sys.stdin.read()\n"   # 寫出 ready 檔後阻塞在 stdin，直到測試關閉 stdin 才結束
)

MEASURE_DOC_KEYS = frozenset({
    "schema_version", "measured_at", "cli_configured", "cli_resolved", "cli_sha256", "install_dir",
    "release_manifest_sha256", "bundle_tree_sha256", "runtime_tree_sha256", "entry_dir_sha256",
    "daemon_configured", "daemon_resolved", "daemon_sha256", "error",
})


def _spawn_ready_child(argv: list[str], stderr_path: pathlib.Path) -> subprocess.Popen[bytes]:
    with stderr_path.open("wb") as stderr:
        return subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=stderr)


def _await_ready(child: subprocess.Popen[bytes], ready: pathlib.Path, stderr_path: pathlib.Path) -> None:
    """只等明確事件：ready 檔出現；子行程提早結束或逾時即失敗。"""
    deadline = time.monotonic() + READY_DEADLINE_S
    while not ready.exists():
        if child.poll() is not None:
            detail = stderr_path.read_text(encoding="utf-8", errors="replace")
            pytest.fail(f"子行程在寫出 ready 檔前就結束了：rc={child.returncode}；stderr={detail!r}")
        if time.monotonic() > deadline:
            pytest.fail(f"等不到 ready 檔：{READY_DEADLINE_S} 秒上限已到")
        time.sleep(0.01)


def _reap(child: subprocess.Popen[bytes]) -> None:
    """結束並回收子行程：先關 stdin 讓它自行離開，逾時才強制結束。"""
    try:
        if child.stdin is not None:
            child.stdin.close()
    except OSError:
        pass
    try:
        child.wait(timeout=10.0)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait(timeout=10.0)


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_live_daemon_records_argv(tmp_path: pathlib.Path) -> None:
    """T-34：起一個 Python 子行程，argv 為已知值，等它寫出 ready 檔後量測；量測列含 argv 且等於已知值。"""
    import realhw.deployed_content as dc

    script = tmp_path / "ready_child.py"
    script.write_text(CHILD_SCRIPT, encoding="utf-8")
    ready = tmp_path / "ready.flag"
    known_argv = [sys.executable, "-I", "-B", str(script), str(ready), *KNOWN_TAIL]
    image = pathlib.Path(os.path.realpath(sys.executable))

    stderr_path = tmp_path / "child.stderr"
    child = _spawn_ready_child(known_argv, stderr_path)
    try:
        _await_ready(child, ready, stderr_path)
        assert ready.read_text(encoding="utf-8") == str(child.pid), "ready 檔必須由被量測的那個行程寫出"
        assert child.poll() is None, "量測時子行程必須仍在執行"
        row = dc.live_daemon(child.pid, image.parent)

        assert "argv" in row, "量測列必須含 argv（ID-1）"
        assert row["argv"] == known_argv
        # 既有欄位不變
        assert row["pid"] == child.pid
        assert row["image_path"] == str(image)
        assert row["image_sha256"] == _sha256_bytes(image.read_bytes())
        assert row["in_install"] is True
        assert row["error"] is None
    finally:
        _reap(child)
    assert child.returncode is not None, "子行程必須已被回收"

    # deployed-content.v1：measure() 文件欄位不變，不因 argv 而新增欄位或升版（P-41）
    cli = tmp_path / "bin" / "serialwrap"
    cli.parent.mkdir()
    cli.write_bytes(b"cli")
    doc = dc.measure(cli)
    assert doc["schema_version"] == "deployed-content.v1"
    assert set(doc) == MEASURE_DOC_KEYS
    assert "argv" not in doc and "daemon_live" not in doc


# ---------------------------------------------------------------- T-39a：分類器與 P-11 行程實測向量的一致性

T39A_VECTORS = [
    "accepted",
    "wrong_interpreter",
    "wrong_script",
    "runtime_sha_mismatch",
    "guard_only_requires_python_manifest",
    "guard_only_prefix_outside_bundle",
]
GUARD_ONLY = frozenset({"guard_only_requires_python_manifest", "guard_only_prefix_outside_bundle"})

# 前 4 個向量：P-11 通過 ⇔ 分類器判 python；P-11 拒收時分類器的 reason 依 ID-2 固定順序（設計 T-39 第 2 點）
T39A_REJECT_REASON = {
    "wrong_interpreter": "not_in_install",     # 系統直譯器在配對包外
    "wrong_script": "argv_not_entry",
    "runtime_sha_mismatch": "sha_mismatch",
}

# 後 2 個守門向量：分類器會讀的欄位與接受向量相同，結果仍是 python；這兩個向量由 P-11 的守門拒收
GUARD_SCOPE_NOTE = (
    "守門向量不在分類器範圍：分類器會讀的欄位（量測列與 manifest 的 entry／launcher／runtime）與接受向量相同，"
    "結果仍是 python；宣告守門與啟動入口守門由 P-11（slice21 harness）負責"
)


def _fakes_ab_pair() -> Any:
    import fakes_ab_pair

    return fakes_ab_pair


def _pair_harness(monkeypatch: pytest.MonkeyPatch) -> Any:
    for sub in ("tests/contract_blackbox", "tests/contract_blackbox/slice21"):
        monkeypatch.syspath_prepend(str(REPO_ROOT / sub))
    import harness

    return harness


def _classifier_inputs(scene: Any) -> dict[str, Any]:
    """分類器會讀的全部來源：合成 /proc 的 exe 與 cmdline、runtime 檔位元組，以及 manifest 的 entry／launcher／runtime。"""
    fp = _fakes_ab_pair()
    proc_dir = scene.proc_root / str(scene.pid)
    daemon = fp.read_json(scene.manifest_path)["components"]["daemon"]
    return {
        "exe_link": os.readlink(proc_dir / "exe"),
        "cmdline": (proc_dir / "cmdline").read_bytes(),
        "runtime_file_sha256": fp.sha256_file(scene.interpreter),
        "entry": daemon["entry"],
        "launcher": daemon["launcher"],
        "runtime": daemon["runtime"],
    }


def _apply_vector(scene: Any, vector: str) -> list[str]:
    """把場景改成指定向量，回傳餵給 P-11 的啟動 prefix（與 tests/test_slice21_identity_pair.py 的場景相同）。"""
    fp = _fakes_ab_pair()
    prefix = list(scene.prefix)
    if vector == "wrong_interpreter":
        system = pathlib.Path(os.path.realpath(getattr(sys, "_base_executable", sys.executable)))
        scene.write_proc(exe=system, cmdline=[str(system), "-I", "-B", str(scene.script)])
    elif vector == "wrong_script":
        repo_script = fp.REPO_ROOT / "serialwrapd.py"
        assert repo_script.is_file()
        scene.write_proc(exe=scene.interpreter, cmdline=[str(scene.interpreter), "-I", "-B", str(repo_script)])
    elif vector == "runtime_sha_mismatch":
        scene.interpreter.write_bytes("#!/bin/sh\n# 位元組與 manifest 不同的直譯器\n".encode("utf-8"))
    elif vector == "guard_only_requires_python_manifest":
        # 只改宣告的 implementation；其餘（exe、cmdline、runtime SHA）都不變
        fp.rewrite_manifest(scene.bundle, lambda m: m["components"]["daemon"].__setitem__("implementation", "rust"))
    elif vector == "guard_only_prefix_outside_bundle":
        # 只換啟動 prefix；量測與 manifest 完全不變（行程本身看不到 prefix）
        outside = fp.write(scene.root / "elsewhere" / "serialwrapd", b"\x7fELF-stub\n", 0o755)
        prefix = [str(outside)]
    else:
        assert vector == "accepted"
    return prefix


@pytest.mark.posix_only
@pytest.mark.memory_only
@pytest.mark.parametrize("vector", T39A_VECTORS)
def test_classifier_agrees_with_pair_identity_vectors(
    tmp_path: pathlib.Path,
    monkeypatch: pytest.MonkeyPatch,
    record_property: Any,
    vector: str,
) -> None:
    """T-39a：以 P-11 的既有場景建合成 /proc，經 ``live_daemon(..., proc_root=...)`` 量測後餵給分類器；
    同一場景也餵給現行 ``_pair_identity_failure``（不改 harness）。

    前 4 個向量：P-11 通過 ⇔ 分類器判 python。後 2 個守門向量：P-11 拒收，分類器仍判 python，
    並明確記錄「不在分類器範圍，由 P-11 守門負責」。
    """
    import realhw.deployed_content as dc

    fp = _fakes_ab_pair()
    harness = _pair_harness(monkeypatch)
    scene = fp.make_identity_scene(tmp_path)
    accepted_inputs = _classifier_inputs(scene)

    prefix = _apply_vector(scene, vector)

    # 現行 P-11：這一半在現行程式上就能算出
    p11_failure = harness._pair_identity_failure(scene.proc_root / str(scene.pid), prefix, str(scene.manifest_path))
    assert (p11_failure is None) == (vector == "accepted"), f"P-11 對 {vector} 的結論與既有測試不符：{p11_failure!r}"

    # 同一場景經共用量測函式與分類器
    row = dc.live_daemon(scene.pid, scene.bundle, proc_root=str(scene.proc_root))
    assert row["pid"] == scene.pid
    manifest = fp.read_json(scene.manifest_path)
    implementation, reason = _classify(row, manifest, scene.bundle)

    if vector in GUARD_ONLY:
        record_property("scope_note", GUARD_SCOPE_NOTE)
        assert p11_failure is not None, "守門向量必須被 P-11 拒收"
        assert _classifier_inputs(scene) == accepted_inputs, "守門向量的分類器輸入必須與接受向量完全相同"
        assert (implementation, reason) == ("python", None), GUARD_SCOPE_NOTE
        return

    assert (implementation == "python") == (p11_failure is None), (
        f"{vector}：P-11 結論 {p11_failure!r} 與分類器結果 {(implementation, reason)!r} 不一致"
    )
    if vector == "accepted":
        assert (implementation, reason) == ("python", None)
    else:
        assert implementation is None
        assert reason == T39A_REJECT_REASON[vector]
