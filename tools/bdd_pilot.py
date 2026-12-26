"""從既有 YAML 產生只新增的 pytest-bdd 試點（issue 270）。"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
FEATURE_DIR = ROOT / "tests/bdd/features"
PILOT_CASES = ("l15-half-prompt", "l15-reject-zero-tx", "l15-dut-silent")


def render_feature(path: Path) -> str:
    """完整保留每個步驟的參數與 expect；未知能力拒絕產生。"""
    data = path.read_bytes()
    raw = yaml.safe_load(data)
    meta = raw["meta"]
    caps = meta["scenario"]["capabilities"]
    if set(caps) != {"posix_pty", "process_rpc"}:
        raise ValueError("試點僅支援 posix_pty、process_rpc 的 Linux 情境")
    if raw["bridge"] != {"applicable": True, "only": True, "compare": "full"}:
        raise ValueError("試點必須使用既有 bridge full 比較器")
    lines = [
        "# 此檔由 python3 -m tools.bdd_pilot 產生，請勿手改。",
        f"# YAML SHA256: {hashlib.sha256(data).hexdigest()}",
        "@posix_only " + " ".join(f"@{cap}" for cap in caps),
        f"Feature: {meta['name']}",
        f"  {meta['description']}",
        "",
        f"  Scenario: {path.stem.replace('-', '_')}",
        f'    Given 準備 YAML 情境 "{path.stem}" 的 target 與 profile',
        "    When 以既有 harness 啟動隔離 daemon 與 bridge",
    ]
    for index, step in enumerate(raw["steps"]):
        # JSON docstring 可無損表示 YAML 中的換行、型別與巢狀 expect。
        payload = json.dumps(step, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        keyword = "Then" if step["action"].startswith("assert_") or "expect" in step else "When"
        lines.extend([
            f'    {keyword} 執行 YAML 步驟 {index}「{step["action"]}」',
            '      """', f"      {payload}", '      """',
        ])
    lines.append("    Then 既有 runner 的完整結果必須為 PASS")
    return "\n".join(lines) + "\n"


def generated_features() -> dict[str, str]:
    return {f"{name}.feature": render_feature(ROOT / "func-test/scenarios" / f"{name}.yaml")
            for name in PILOT_CASES}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="唯讀核對已提交 feature 與 YAML 同步")
    args = parser.parse_args()
    expected = generated_features()
    if args.check:
        actual = {p.name: p.read_text(encoding="utf-8") for p in FEATURE_DIR.glob("*.feature")}
        if actual != expected:
            print("BDD feature 與 YAML 不同步；請執行 python3 -m tools.bdd_pilot")
            return 1
        return 0
    FEATURE_DIR.mkdir(parents=True, exist_ok=True)
    for name, content in expected.items():
        (FEATURE_DIR / name).write_text(content, encoding="utf-8", newline="\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
