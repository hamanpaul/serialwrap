#!/usr/bin/env python3
"""產生 p287 的 Rust-only BC-11 detail fixture，不呼叫 Python 或 Rust 產品程式。"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEST = ROOT / "contracts" / "golden" / "v051" / "p287_never_rx.ndjson"


def never_rx_hint(real_path: str | None) -> str:
    place = f"（{real_path}）" if real_path else ""
    return (
        f"自 attach 起未收到任何 RX 位元組{place}；本次 probe 的 host TX 寫入已完成，"
        "但未觀察到 DUT TX 回傳位元組。請分別檢查 host TX → DUT RX、DUT TX → host RX 與共地，"
        "也檢查 DUT 電源、console 埠和鮑率設定。零 RX 無法單獨判定接線、鮑率或 USB 問題；"
        "host 已完成寫入不代表 DUT 已收到。Linux／WSL 可另查 dmesg 的 USB／usbip 錯誤；"
        "Windows 可檢查裝置與 USB 連線狀態。"
    )


def rows() -> list[dict[str, object]]:
    cases: list[dict[str, object]] = []
    predicate_cases = [
        ("PROMPT_UNAVAILABLE", 0, 0.0, True),
        ("PROMPT_UNAVAILABLE", 0, -1.0, True),
        ("PROMPT_UNAVAILABLE", 1, 0.0, False),
        ("PROMPT_UNAVAILABLE", 0, 5.0, False),
        ("SHELL_PROMPT_TIMEOUT", 0, 0.0, False),
        ("READY_NONCE_TIMEOUT", 0, 0.0, False),
        ("", 0, 0.0, False),
    ]
    for index, (err, rx_delta, last_rx_mono, expected) in enumerate(predicate_cases, 1):
        cases.append({
            "bc": "BC-11",
            "err": err,
            "id": f"p287:predicate:{index:02d}",
            "kind": "never_rx",
            "last_rx_mono": last_rx_mono,
            "never_rx": expected,
            "rx_delta": rx_delta,
            "scope": "rust_only",
        })

    raw_counter_cases = [
        ("PROMPT_UNAVAILABLE", 0, 0, 0.0, True, True),
        ("PROMPT_UNAVAILABLE", 4, 4, 0.0, True, False),
        ("PROMPT_UNAVAILABLE", 4, 3, 0.0, True, False),
        ("PROMPT_UNAVAILABLE", None, 0, 0.0, True, False),
        ("PROMPT_UNAVAILABLE", 0, None, 0.0, True, False),
        ("PROMPT_UNAVAILABLE", 0, 1, 0.0, True, False),
        ("PROMPT_UNAVAILABLE", 2, 3, 0.0, True, False),
        ("PROMPT_UNAVAILABLE", 0, 0, 90.0, True, False),
        ("PROMPT_UNAVAILABLE", 0, 0, 0.0, False, False),
    ]
    for index, (err, before, after, last_rx_mono, probe_failed_after_tx, has_detail) in enumerate(raw_counter_cases, 1):
        cases.append({
            "bc": "BC-11",
            "err": err,
            "has_detail": has_detail,
            "id": f"p287:raw-counter:{index:02d}",
            "kind": "raw_counter",
            "last_rx_mono": last_rx_mono,
            "probe_failed_after_tx": probe_failed_after_tx,
            "rx_after": after,
            "rx_before": before,
            "scope": "rust_only",
        })

    for index, path in enumerate(("/dev/serial/by-id/example", "", None), 1):
        cases.append({
            "bc": "BC-11",
            "id": f"p287:hint:{index:02d}",
            "kind": "never_rx_hint",
            "real_path": path,
            "scope": "rust_only",
            "text": never_rx_hint(path),
        })
    return cases


def render() -> str:
    return "".join(
        json.dumps(row, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n"
        for row in rows()
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="檢查 fixture 是否與規格矩陣一致")
    args = parser.parse_args()
    expected = render()
    if args.check:
        try:
            actual = DEST.read_text(encoding="utf-8")
        except OSError as exc:
            print(f"fixture 不可讀：{DEST}: {exc}", file=sys.stderr)
            return 1
        if actual != expected:
            print(f"fixture 與規格矩陣不符：{DEST}", file=sys.stderr)
            return 1
        print(f"OK {DEST.relative_to(ROOT)} ({len(rows())} rows)")
        return 0
    DEST.parent.mkdir(parents=True, exist_ok=True)
    DEST.write_text(expected, encoding="utf-8")
    print(f"WROTE {DEST.relative_to(ROOT)} ({len(rows())} rows)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
