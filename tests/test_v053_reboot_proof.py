"""0.5.3 工作線 A6 的 C4：宣稱重開機的案例必須以板端 boot_id（沒有時用 uptime）證明真的重開過。

依據：``docs/rust-refactor/reviews/rulings/v053.md``「TestPilot 與實機案例（A6）」C4。
假板見 ``tests/fakes_rebootboard.py``：案例送出的證明命令用真的 ``sh`` 執行，只換掉兩個 ``/proc`` 檔案。

情況表（前五支每支都跑；✗＝FAIL「無法證明重開」）：

| 重開前 | 重開後 | 結果 |
|---|---|---|
| boot_id A | boot_id B | 照原判定（PASS） |
| boot_id A | boot_id A（指令被接受、狀態與 log 都像重開過） | ✗ |
| boot_id A | 前一次的回應（內容是另一個 boot_id 與很小的 uptime） | ✗ |
| boot_id A | boot_id 檔讀取失敗（uptime 很小也不算） | ✗ |
| 沒有 boot_id 檔，uptime 大 | uptime 變小 | 照原判定（PASS） |
| 沒有 boot_id 檔，uptime 大 | uptime 沒變小／讀取失敗 | ✗ |
| 兩者都取不到 | — | ✗，而且不送重開指令 |
"""
from __future__ import annotations

import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "regression"))
sys.path.insert(0, str(REPO_ROOT / "tests"))

from fakes_rebootboard import NEW_ID, OLD_ID, RebootBoard  # noqa: E402
from realhw.cases import p1_restart  # noqa: E402
from serialwrap_regression.cases import f09_boot_uboot as f9  # noqa: E402
from serialwrap_regression.cases import f09_brcm_reboot_login as f9_bcm  # noqa: E402

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

UNPROVEN = "無法證明重開"
CASES = {
    "p1-rst-reboot": p1_restart.p1_rst_reboot,
    "p1-rst-bootwindow": p1_restart.p1_rst_bootwindow,
    "f9-reboot-autoboot-unmolested": f9.f9_reboot_autoboot_unmolested,
    "f9-quiet-window-agent-passthrough": f9.f9_quiet_window_agent_passthrough,
    "f9-attach-during-boot-reprobes": f9.f9_attach_during_boot_reprobes,
}
five = pytest.mark.parametrize("case_id", sorted(CASES))


def _drive(monkeypatch, root, case_id, *, cfg=None, **board):
    fake = RebootBoard(root / "board", **board)
    fake.install(monkeypatch)
    result = CASES[case_id](fake.ctx(**(cfg or {})))
    return fake, result


def _assert_unproven(result):
    assert (result.verdict, result.reason_code) == ("FAIL", "reboot_unproven"), result
    assert UNPROVEN in result.reason


@five
def test_real_reboot_passes(tmp_path, monkeypatch, case_id):
    """重開成功 → PASS，而且重開指令確實送到了板子。"""
    fake, result = _drive(monkeypatch, tmp_path, case_id)
    assert result.verdict == "PASS", result
    assert fake.current_id == NEW_ID and "reboot" in fake.events


@five
def test_accepted_but_not_rebooted_fails(tmp_path, monkeypatch, case_id):
    """``reboot`` 被接受、session 照樣 RECOVERING → READY、log 留著前一次的 U-Boot 畫面，但板子沒有重開 → FAIL。"""
    fake, result = _drive(monkeypatch, tmp_path, case_id, reboots=False)
    assert "reboot" in fake.events and fake.current_id == OLD_ID
    _assert_unproven(result)


@five
@pytest.mark.parametrize("replay", ["only", "then_real"])
def test_replayed_previous_answer_fails(tmp_path, monkeypatch, case_id, replay):
    """讀到的是前一次的回應（內容像另一次開機）：只有舊回應、或舊回應排在真回應前面，都不能算重開過。"""
    _fake, result = _drive(monkeypatch, tmp_path, case_id, reboots=False, replay=replay)
    _assert_unproven(result)


@five
def test_boot_id_unreadable_after_reboot_fails(tmp_path, monkeypatch, case_id):
    """重開前有 boot_id、重開後讀取失敗：板子有這個檔，不得改用 uptime 湊證據。"""
    _fake, result = _drive(monkeypatch, tmp_path, case_id, after_boot_id="unreadable")
    _assert_unproven(result)


@five
def test_uptime_is_used_only_without_boot_id(tmp_path, monkeypatch, case_id):
    """板子沒有 boot_id 檔時改看 uptime：變小 → PASS；沒變小 → FAIL。"""
    _fake, passed = _drive(monkeypatch, tmp_path / "up", case_id, boot_id="missing")
    assert passed.verdict == "PASS", passed
    _fake, failed = _drive(monkeypatch, tmp_path / "same", case_id, boot_id="missing", reboots=False)
    _assert_unproven(failed)


@five
def test_uptime_unreadable_after_reboot_fails(tmp_path, monkeypatch, case_id):
    _fake, result = _drive(monkeypatch, tmp_path, case_id, boot_id="missing", after_uptime="unreadable")
    _assert_unproven(result)


@five
def test_no_baseline_fails_without_rebooting(tmp_path, monkeypatch, case_id):
    """重開前兩者都取不到：證明不了，直接 FAIL，不白白重開板子。"""
    fake, result = _drive(monkeypatch, tmp_path, case_id, boot_id="missing", uptime="unreadable")
    _assert_unproven(result)
    assert "reboot" not in fake.events


@five
def test_reboot_cmd_from_testbed(tmp_path, monkeypatch, case_id):
    """testbed 的 ``reboot_cmd`` 取代預設的 ``reboot``。"""
    fake, result = _drive(monkeypatch, tmp_path, case_id, cfg={"reboot_cmd": "board-reset now"},
                          reboot_word="board-reset now")
    assert result.verdict == "PASS", result
    assert "board-reset now" in fake.commands
    assert not any(command.strip() == "reboot" for command in fake.commands)


def test_quiet_window_marker_on_old_system_is_discarded(tmp_path, monkeypatch):
    """READY 太早回來、命令落在還沒關機的舊系統：那次 marker 作廢，等真的重開後重送才算數。"""
    fake, result = _drive(monkeypatch, tmp_path, "f9-quiet-window-agent-passthrough", stale_ready_s=20.0)
    assert result.verdict == "PASS", result
    markers = {text: at for text, at in fake.executed_at.items() if "AFTER_BOOT_" in text}
    assert len(markers) >= 2, "舊系統上的那一次也應該有送出"
    assert max(markers.values()) >= fake.reboot_at + fake.boot_s


def test_attach_during_boot_does_not_cancel_the_reboot(tmp_path, monkeypatch):
    """clear 會取消還沒送到板子的命令；案例要等 reboot 送出去之後才 clear。"""
    fake, result = _drive(monkeypatch, tmp_path, "f9-attach-during-boot-reprobes")
    assert result.verdict == "PASS", result
    assert fake.events[:3] == ["reboot", "clear", "attach"]


@five
def test_never_back_to_ready_keeps_its_own_failure(tmp_path, monkeypatch, case_id):
    """板子開不起來：仍是原本的 FAIL 原因，不因新增的證明步驟變成別的。"""
    _fake, result = _drive(monkeypatch, tmp_path, case_id, boot_s=9999.0)
    assert result.verdict == "FAIL"
    assert result.reason_code in {"reboot_ready_timeout", "bootwindow_ready_timeout", "autoboot_interrupted",
                                  "boot_not_ready", "stuck_detached"}, result


# ---------------------------------------------------------------- 其他宣稱重開的案例（C4 括號內「以及其他」）


def test_fake_clock_only_moves_when_the_case_waits(tmp_path, monkeypatch):
    """假板用真的 ``sh`` 執行命令；子行程關了輸出、還沒結束時（主機忙碌就會這樣），回收它的等待不得推動假時鐘。"""
    board = RebootBoard(tmp_path)
    board.install(monkeypatch)
    before = board.now
    assert board._shell("echo READY; exec >&- 2>&-; sleep 0.2").strip().endswith("READY")
    assert board.now == before


def _drive_fn(monkeypatch, root, fn, **board):
    fake = RebootBoard(root / "board", **board)
    fake.install(monkeypatch)
    return fake, fn(fake.ctx())


def test_uboot_case_needs_both_reboots_proven(tmp_path, monkeypatch):
    """``f9-uboot-readonly-and-console-kept``：畫面上的 ``=> `` 可能是前一次開機留下的，離開後要證明真的重開過。"""
    _fake, passed = _drive_fn(monkeypatch, tmp_path / "ok", f9.f9_uboot_readonly_and_console_kept)
    assert passed.verdict == "PASS", passed
    _fake, failed = _drive_fn(monkeypatch, tmp_path / "stale", f9.f9_uboot_readonly_and_console_kept,
                              reboots=False)
    _assert_unproven(failed)


@pytest.mark.parametrize("window", [True, False])
def test_spontaneous_reboot_needs_proof(tmp_path, monkeypatch, window):
    """``f9-spontaneous-reboot-agent-gated``：沒有重開 → FAIL；重開了但受測窗口沒出現 → 仍是原本的 SKIP。"""
    _fake, failed = _drive_fn(monkeypatch, tmp_path / "no", f9.f9_spontaneous_reboot_agent_gated,
                              reboots=False, spontaneous_window=window)
    _assert_unproven(failed)
    _fake, done = _drive_fn(monkeypatch, tmp_path / "yes", f9.f9_spontaneous_reboot_agent_gated,
                            spontaneous_window=window)
    if window:
        assert done.verdict == "PASS", done
    else:
        assert (done.verdict, done.reason_code) == ("SKIP", "quiet_window_not_observed")


@pytest.mark.parametrize("fn, board", [
    (f9.f9_reboot_stale_ready, {}),
    (f9.f9_expect_reboot_chained, {}),
    (f9_bcm.f9_brcm_spaced_prompt_reboot_login, {"platform": "bcm"}),
], ids=["f9-reboot-stale-ready", "f9-expect-reboot-chained", "f9-brcm-spaced-prompt-reboot-login"])
def test_missing_baseline_is_a_failure_not_a_skip(tmp_path, monkeypatch, fn, board):
    """重開前 boot_id 與 uptime 都取不到：C4 規定 FAIL，不再記成 SKIP。"""
    fake, result = _drive_fn(monkeypatch, tmp_path, fn, boot_id="missing", uptime="unreadable", **board)
    _assert_unproven(result)
    assert "reboot" not in fake.events


@pytest.mark.parametrize("board", [{}, {"boot_id": "missing"}], ids=["boot_id", "uptime"])
def test_expect_reboot_chained_accepts_either_proof(tmp_path, monkeypatch, board):
    _fake, passed = _drive_fn(monkeypatch, tmp_path / "ok", f9.f9_expect_reboot_chained, **board)
    assert passed.verdict == "PASS", passed
    _fake, failed = _drive_fn(monkeypatch, tmp_path / "no", f9.f9_expect_reboot_chained, reboots=False, **board)
    assert failed.verdict == "FAIL"
