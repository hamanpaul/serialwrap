"""issue 322 U9：硬體能力分派與 WSL 轉送，全部使用文字與 Linux bash。"""
from pathlib import Path
import importlib.util
import os
import re
import subprocess
import sys

import pytest

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]
ROOT = Path(__file__).resolve().parents[1]
NAME = "cap_windows_usb_adapter__u2_known_usb_adapter_identity"


def test_u9_adapter_is_independent_and_available_without_test_fakes():
    spec = importlib.util.spec_from_file_location("i322_collector", ROOT / "scripts/rust/cargo_l1_results.py")
    collector = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = collector
    spec.loader.exec_module(collector)
    sources = list((ROOT / "crates/sw-pal/tests").glob("*.rs"))
    selected = [(p, p.read_text(encoding="utf-8")) for p in sources if f"fn {NAME}(" in p.read_text(encoding="utf-8")]
    assert len(selected) == 1, "新能力必須恰有一個硬體案例"
    path, text = selected[0]
    assert '#![cfg(feature = "test-fakes")]' not in text
    assert 'required-features' not in text
    assert collector.capability_of(NAME) == "windows_usb_adapter"
    assert "cap_windows_native__" not in NAME
    assert "cap_windows_native__u2_known_usb_adapter_identity" not in "\n".join(p.read_text(encoding="utf-8") for p in sources)
    assert '"--list"' in text and '"--exact"' in text and '"--ignored"' in text, "原生入口必須驗證點名收集"
    assert 'assert_eq!(names, vec![USB_ADAPTER_TEST])' in text


def test_u9_runner_forwards_both_adapter_values():
    text = (ROOT / "scripts/rust/win-runner.sh").read_text(encoding="utf-8")
    # 只執行既有轉送函式與白名單迴圈，不啟動 Windows 程式或 runner 本體。
    start = text.index("append_wsl_env()")
    end = text.index("\n}", start) + 2
    forwarding = re.search(r"for name in SW_TEST_CAPS .*?\ndone", text, re.S).group()
    script = text[start:end] + '\nwsl_env=""\n' + forwarding + '\nprintf "%s" "$wsl_env"\n'
    values = {"SW_TEST_USB_COM": "COM20", "SW_TEST_USB_VID_PID": "10c4:ea60"}
    env = {k: v for k, v in os.environ.items() if not k.startswith("SW_TEST_")}
    result = subprocess.run(["bash", "-c", script], env={**env, **values, "WSLENV": ""}, text=True, capture_output=True, timeout=30)
    assert result.returncode == 0, result.stderr
    names = result.stdout.split(":")
    for name in values:
        assert names.count(name) == 1, f"缺少轉送：{name}"
