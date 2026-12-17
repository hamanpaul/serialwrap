# tests/test_stage3_ab_pair_adapter.py
"""Stage 3 N2：adapter 對 A 配對包的清點（design-newwork §5.2 P-15 的 V-1～V-6 與標準函式庫樹雜湊，§5.4 BB 列）。

這兩個測試在 §5.4 表中歸 BB（contract-blackbox adapter 的測試）。放在本檔而不是 ``test_stage3_suites_blackbox.py``，
是因為後者是模組層 ``core_portable``，而這兩個測試需要 git、bash 替身、symlink 與 ``posix_only``；
``tests/test_resource_markers.py`` 禁止在同一模組混用模組層與函式層的平台 marker。測試名與設計表一致（SPEC-GAPS 已註記）。

做法：以 ``fakes_ab_pair`` 建出「builder 的產物」（需要 builder，紅燈），嫁接進 5B-2 的 A/B manifest，用 5B-2 的
adapter（``run_side``）跑 A 側：

- 正控：未動過的 A 包通過，且 A 側啟動前、全部案例結束後各呼叫一次 ``tools.stage3.ab_pair_tree.verify_pair_bundle``；
- 竄改後 A 側判 ``INFRA_ERROR``，說明只含受控字串（不含任何暫存路徑）；
- 「啟動前」的竄改不得啟動任何 pytest；「案例跑完後」的竄改由案例執行中的副作用造成。

本檔為 posix_only、memory_only。
"""
from __future__ import annotations

import importlib
from pathlib import Path
from typing import Any, Callable

import pytest

import fakes_ab_pair as fp
import test_stage3_suites_blackbox as bbt
from tools.stage3 import ab_manifest

make_ctx = bbt.make_ctx          # fixture：重用 5B-2 檔的 make_ctx

pytestmark = [pytest.mark.posix_only, pytest.mark.memory_only]

BB = bbt.BB
SITE = fp.SITE


# ---------------------------------------------------------------- 共用工具


def _pair_ctx(make_ctx: Callable[..., Any], tmp_path: Path, capfd: Any) -> tuple[Any, fp.World, Path]:
    """建 A 包（含標準函式庫內的 symlink）、嫁接進 A/B manifest 並重新載入。"""
    world = fp.make_world(tmp_path / "pair", version="1.0.0")
    stdlib = world.fake_stdlib()
    external = tmp_path / "pair-external" / "real_mod.py"
    fp.write(external, "EXT = 1\n")
    fp.add_symlink(stdlib / "link.py", external)
    run = fp.build_ok(world, capfd)
    ctx = make_ctx(case_ids=(BB,))
    path = fp.graft_pair(ctx.m.repo_root, world, world.out, run.last["manifest_sha256"])    # 錨點抄自 builder stdout
    ctx.m = ab_manifest.load_manifest(path, repo_root=ctx.m.repo_root)
    assert ctx.side("A").manifest_doc["stage"] == "ab-pair"
    return ctx, world, external


def _record_verify(monkeypatch: pytest.MonkeyPatch) -> list[Any]:
    """記錄 adapter 對共用驗證函式的每次呼叫結果（函式只有一份，builder 與 adapter 共用）。"""
    module = importlib.import_module("tools.stage3.ab_pair_tree")
    original = module.verify_pair_bundle
    results: list[Any] = []

    def wrapper(*args: Any, **kwargs: Any) -> Any:
        result = original(*args, **kwargs)
        results.append(result)
        return result

    monkeypatch.setattr(module, "verify_pair_bundle", wrapper)
    adapter = bbt._adapter()
    if hasattr(adapter, "verify_pair_bundle"):
        monkeypatch.setattr(adapter, "verify_pair_bundle", wrapper)
    return results


def _controlled(result: Any, *paths: Path) -> None:
    notes = [str(note) for note in result.notes]
    assert notes, "INFRA 必須附說明"
    assert not bbt._has_note(result, "unsupported runner")
    for note in notes:
        for path in paths:
            assert str(path) not in note, f"說明只准含受控字串，不得含路徑：{note!r}"


def _positive_control(ctx: Any, results: list[Any]) -> int:
    bbt._pass(ctx, "A")
    assert [item.ok for item in results] == [True, True], \
        "正控：未動過的 A 包通過，且 adapter 在 A 側啟動前、全部案例結束後各以共用函式清點一次"
    results.clear()
    return len(ctx.runner.pytest_calls())


# ---------------------------------------------------------------- 在已建好的 A 包植入快取


def test_pair_cache_planted_after_build_rejected(tmp_path, capfd, monkeypatch, make_ctx):
    ctx, world, _ = _pair_ctx(make_ctx, tmp_path, capfd)
    results = _record_verify(monkeypatch)
    calls = _positive_control(ctx, results)
    planted = fp.make_stale_pyc(ctx.side("A").bundle_dir / SITE / "sw_core" / "marker_mod.py")
    assert planted.is_file()
    inst, result = ctx.run("A", round=2)
    assert result.status == "INFRA_ERROR", result.notes
    assert results and results[0].ok is False and results[0].step == "V-5", results
    assert len(ctx.runner.pytest_calls()) == calls, "啟動前清點不符：A 側不得啟動任何 pytest（daemon 未啟動）"
    _controlled(result, tmp_path, ctx.tmp, world.root)
    assert (inst.report_dir / "endpoints.json").is_file()


# ---------------------------------------------------------------- 啟動前／案例後／載入後的清點


SCENARIOS = {
    # 名稱：(發生時點, 共用函式在該時點停下的步驟；None＝V-1～V-6 都通過，改由標準函式庫樹雜湊判定)
    "added_before": ("before", "V-5"),
    "modified_before": ("before", "V-5"),
    "cache_after": ("after", "V-5"),
    "stdlib_drift": ("before", None),
    "stdlib_drift_after": ("after", None),
    "chain_rewritten_after_load": ("before", "V-2"),
    "stdlib_symlink_target_changed": ("before", None),
}


def _mutation(kind: str, ctx: Any, world: fp.World, external: Path) -> Callable[[], None]:
    pack = Path(ctx.side("A").bundle_dir)
    assert world.stdlib_dir is not None

    def added() -> None:
        fp.write(pack / "py" / "extra_unlisted.py", "X = 1\n")

    def modified() -> None:
        fp.corrupt_last_byte(pack / "py" / "serialwrapd.py")

    def cache() -> None:
        fp.plant_leaked_pyc(pack / SITE / "sw_core" / "marker_mod.py")

    def stdlib() -> None:
        fp.write(world.stdlib_dir / "os.py", "# 標準函式庫被改動\n")

    def chain() -> None:
        fp.rewrite_pair_chain_consistently(pack)

    def symlink_target() -> None:
        fp.write(external, "EXT = 2\n")

    return {
        "added_before": added, "modified_before": modified, "cache_after": cache, "stdlib_drift": stdlib,
        "stdlib_drift_after": stdlib, "chain_rewritten_after_load": chain,
        "stdlib_symlink_target_changed": symlink_target,
    }[kind]


@pytest.mark.parametrize("kind", list(SCENARIOS))
def test_adapter_pair_tree_verified_before_and_after(tmp_path, capfd, monkeypatch, make_ctx, kind):
    when, step = SCENARIOS[kind]
    ctx, world, external = _pair_ctx(make_ctx, tmp_path, capfd)
    results = _record_verify(monkeypatch)
    calls = _positive_control(ctx, results)
    mutate = _mutation(kind, ctx, world, external)
    if when == "before":
        mutate()
    else:
        ctx.bb.set(BB, side="A", round=2, side_effect=lambda env: mutate())
    inst, result = ctx.run("A", round=2)
    assert result.status == "INFRA_ERROR", (kind, result.notes)
    _controlled(result, tmp_path, ctx.tmp, world.root, external.parent)
    assert results, "adapter 必須呼叫 tools.stage3.ab_pair_tree.verify_pair_bundle"
    if when == "before":
        assert len(ctx.runner.pytest_calls()) == calls, "啟動前的竄改不得讓 A 側啟動任何 pytest"
        failing = results[0]
    else:
        assert len(ctx.runner.pytest_calls()) == calls + 1, "案例已跑完，竄改在案例執行中發生"
        assert results[0].ok is True, "啟動前的清點應通過"
        failing = results[-1]
    if step is None:
        assert all(item.ok for item in results), "標準函式庫的偏離不屬 V-1～V-6；共用函式應通過，由樹雜湊重算判 INFRA"
    else:
        assert failing.ok is False and failing.step == step, (kind, failing)
    assert (inst.report_dir / "endpoints.json").is_file()
