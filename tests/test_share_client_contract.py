"""W4 私有代理契約；不改 Python 0.4.x 表面。"""
import json
from pathlib import Path

import pytest
import yaml

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]
ROOT = Path(__file__).resolve().parents[1]


def test_private_client_contract():
    """新增碼僅屬 helper，普通 daemon RPC 分母不變。"""
    cli = json.loads((ROOT / "contracts/cli_schema.json").read_text(encoding="utf-8"))["x-rust-share-client"]
    rpc = json.loads((ROOT / "contracts/rpc_schema.json").read_text(encoding="utf-8"))
    codes = yaml.safe_load((ROOT / "contracts/error_codes.yaml").read_text(encoding="utf-8"))["codes"]
    assert cli["argv"] == []
    assert cli["binary"] == rpc["x-rust-share-client"]["binary"]
    assert set(rpc["x-rust-share-client"]["errors"]) == {"SHARE_TUNNEL_UNREACHABLE", "SHARE_ENDED"}
    for name in rpc["x-rust-share-client"]["errors"]:
        entry = next(row for row in codes if row["code"] == name)
        assert entry["rust_only"] is True
        assert entry["scope"]["methods"] == (["serialwrap-share", "serialwrap-share-client"] if name == "SHARE_ENDED" else ["serialwrap-share-client"])
        assert all(name not in method.get("errors", []) for method in rpc["x-methods"].values())


def test_unfinished_cleanup_is_reported_by_both_ends():
    """兩端都可能沒清完；同一個碼要列出兩支程式，且先確認記憶才刪代號。"""
    cli = json.loads((ROOT / "contracts/cli_schema.json").read_text(encoding="utf-8"))
    codes = yaml.safe_load((ROOT / "contracts/error_codes.yaml").read_text(encoding="utf-8"))["codes"]
    entry = next(row for row in codes if row["code"] == "SHARE_CLEANUP_PENDING")
    assert entry["scope"] == {"interfaces": ["proc"], "methods": ["serialwrap-share", "serialwrap-share-client"], "platforms": ["posix", "windows"]}
    for side in ("x-rust-share-host", "x-rust-share-client"):
        assert "SHARE_CLEANUP_PENDING" in cli[side]["errors"], side
    assert "先確認記憶已清除，才刪除" in cli["x-rust-share-client"]["rollback"]


def test_stop_evidence_is_authenticated_and_bounded():
    """正式停止已有發送端；故障仍不得推論結束。"""
    rpc = json.loads((ROOT / "contracts/rpc_schema.json").read_text(encoding="utf-8"))
    cli = json.loads((ROOT / "contracts/cli_schema.json").read_text(encoding="utf-8"))["x-rust-share-client"]
    gateway = rpc["x-rust-share-gateway"]
    assert "SHARE_ENDED" in gateway["errors"]
    assert "300 ms" in gateway["stop_evidence"]
    assert "內層 TLS" in gateway["stop_evidence"]
    assert "不推論 ended" in cli["stop_evidence"]


def test_operator_guide_agrees_that_formal_stop_sends_ended():
    """操作說明的狀態表、連線端與 helper 三處對正式停止的說法必須一致。"""
    guide = (ROOT / "docs/share-uart.md").read_text(encoding="utf-8")
    for stale in ["尚無 authenticated ended", "沒有 `ended` 通知", "只關閉撤權 stream"]:
        assert stale not in guide, stale
    lines = guide.splitlines()
    row = next(line for line in lines if line.startswith("| W4 |"))
    states = next(line for line in lines if line.startswith("`benches` 的臨時列"))
    for text in (row, states):
        assert "正式停止" in text and "ended" in text
    assert "單獨撤權、網路中斷或 helper 被殺都不能推論 ended" in guide
