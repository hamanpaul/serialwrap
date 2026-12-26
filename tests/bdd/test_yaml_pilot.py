"""只新增的 Linux 試點；能力 marker 由已提交 feature tags 提供。"""
import pytest

# Windows 的既有 collection hook 在 import 前排除本模組；feature 仍帶平台 tag。
pytestmark = [pytest.mark.posix_only]

try:
    from pytest_bdd import scenario
except ModuleNotFoundError as exc:
    raise pytest.UsageError('請安裝 BDD 測試相依：python3 -m pip install ".[test]"') from exc


@scenario("features/l15-half-prompt.feature", "l15_half_prompt")
def test_l15_half_prompt():
    """分段提示符的中途與終態斷言。"""


@scenario("features/l15-reject-zero-tx.feature", "l15_reject_zero_tx")
def test_l15_reject_zero_tx():
    """拒絕非法命令後 UART 與 WAL 都是零 TX。"""


@scenario("features/l15-dut-silent.feature", "l15_dut_silent")
def test_l15_dut_silent():
    """靜默逾時、恢復與位元組比較。"""
