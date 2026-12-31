"""issue 414 W5 分享端契約；不改 Python 0.4.x 表面與 help golden。"""
import json
import re
from pathlib import Path

import pytest
import yaml

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]
ROOT = Path(__file__).resolve().parents[1]


def _read(path: str) -> str:
    return (ROOT / path).read_text(encoding="utf-8")


def test_host_contract_is_a_private_rust_surface():
    host_errors = {
        "SHARE_CLEANUP_PENDING", "SHARE_DAEMON_DOWN", "SHARE_DEVICE_EXCLUDED", "SHARE_INTEGRITY_FAILED",
        "SHARE_PROBE_FAILED", "SHARE_PROVIDER_UNAVAILABLE", "SHARE_UNSUPPORTED", "DEVICE_NOT_FOUND", "INVALID_ARGS",
    }
    cli = json.loads(_read("contracts/cli_schema.json"))
    host = cli["x-rust-share-host"]
    assert host["binary"] == "serialwrap-share"
    assert set(host["errors"]) == host_errors
    assert host["success"]["required"] == ["ok", "com", "state", "capabilities", "console_url", "connect_command",
                                           "connect_stdin_command", "connection_code", "expires_at", "stop_command"]
    # 占用者查詢是 supervisor 對自己執行檔的私有呼叫，不列入使用者的命令。
    assert host["holder_lookup"]["argv"] == ["port-holders"]
    assert all("port-holders" not in usage for usage in host["argv"])
    assert "系統服務一律不列出" in host["holder_lookup"]["proof"]
    # helper 既有的私有 pipe 介面（無 argv）維持原樣。
    assert cli["x-rust-share-helper"]["argv"] == []
    rpc = json.loads(_read("contracts/rpc_schema.json"))
    codes = {row["code"]: row for row in yaml.safe_load(_read("contracts/error_codes.yaml"))["codes"]}
    for name in host_errors:
        if not name.startswith("SHARE_"):
            continue
        assert codes[name]["rust_only"] is True
        assert codes[name]["reachable"] is True
        assert codes[name]["contract_tests"], name
        assert all(name not in method.get("errors", []) for method in rpc["x-methods"].values())


def test_work_directory_is_described_as_the_fixed_place():
    """工作目錄只有固定的一處，不得寫成隨視窗改變的 TEMP。"""
    host = json.loads(_read("contracts/cli_schema.json"))["x-rust-share-host"]
    assert "TEMP" not in host["state"] and "AppData\\Local\\serialwrap-share-" in host["state"]
    assert "old_state" not in host and "SHARE_CLEANUP_PENDING" in host["no_share"]
    assert host["status"]["phase"][0] == "choosing"
    # 有人持有鎖而沒有分享回答時，不得說成正在啟動。
    assert "log_pending=true" in host["status"]["unanswered"] and "SHARE_CLEANUP_PENDING" in host["status"]["unanswered"]
    assert "phase=starting" not in host["status"]["unanswered"]
    assert "TEMP" not in _read("docs/share.md")
    guide = _read("docs/share-uart.md")
    assert "%TEMP%" not in guide and "AppData\\Local\\serialwrap-share-" in guide


def test_python_help_does_not_gain_share():
    for golden in (ROOT / "contracts/cli_help").rglob("*.txt"):
        assert not re.search(r"^\s+share\b", golden.read_text(encoding="utf-8"), re.M), golden.name


def test_operator_guides_describe_the_same_commands():
    guide = _read("docs/share-uart.md")
    row = next(line for line in guide.splitlines() if line.startswith("| W5 |"))
    assert "尚未實作" not in row
    # 操作細節在 docs/share.md；README 只留入口與連結。
    for text in (guide, _read("docs/share.md")):
        for command in ("serialwrap share COM5", "serialwrap share stop", "serialwrap share status", "--keep-log", "--discard-log"):
            assert command in text, command
    readme = _read("README.md")
    for section in (readme[:readme.index("\n## 繁體中文\n")], readme[readme.index("\n## 繁體中文\n"):]):
        assert "serialwrap share COM5" in section and "](docs/share.md)" in section


def test_shared_hosts_are_told_to_keep_the_code_out_of_argv():
    """一行指令會讓連線碼出現在受邀端主機的行程參數；三處都要指出替代用法。"""
    source = _read("crates/sw-share/src/host/native.rs")
    assert 'let stdin = "serialwrap connect --code-stdin";' in source
    for path in ("docs/share.md", "docs/share-uart.md"):
        assert any("--code-stdin" in line and "其他使用者" in line for line in _read(path).splitlines()), path


def test_provider_pin_matches_documented_release():
    """釘定摘要只有一份來源；文件與程式不一致時失敗。"""
    source = _read("crates/sw-share/src/host/native.rs")
    digest = re.search(r'PROVIDER_SHA256: &str = "([0-9a-f]{64})"', source).group(1)
    version = re.search(r'PROVIDER_VERSION: &str = "([0-9.]+)"', source).group(1)
    guide = _read("docs/share-uart.md")
    assert digest in guide
    assert f"cloudflared {version}" in guide


def test_provider_pin_cannot_be_bypassed_in_shipped_binaries():
    """測試用的位置覆寫會連同摘要一起替換，只能存在於 test-fakes 建置。"""
    hook = "SERIALWRAP_TEST_SHARE_SITE"
    found = []
    for path in sorted((ROOT / "crates").glob("*/src/**/*.rs")):
        lines = path.read_text(encoding="utf-8").splitlines()
        for i, line in enumerate(lines):
            if hook in line:
                assert lines[i - 1].strip() == '#[cfg(feature = "test-fakes")]', f"{path.name}:{i + 1}"
                found.append(path.name)
    assert found == ["native.rs"]
