"""驗證 Windows Cargo runner 可選擇正確的 Stage 1 L1 凍結集合。"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "rust" / "win-test.sh"


@pytest.mark.parametrize(
    ("set_id", "packages"),
    [
        ("s1a_cargo", ["--package", "sw-proto", "--package", "sw-pal", "--package", "sw-cli"]),
        ("s1b_cargo", ["--package", "sw-pal", "--package", "sw-cli"]),
    ],
)
def test_win_test_dry_run_selects_l1_set_and_packages(set_id: str, packages: list[str]) -> None:
    result = subprocess.run(
        ["bash", str(SCRIPT), "--l1-set", set_id, "--dry-run", *packages],
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    assert f"L1 set: {set_id}" in result.stdout
    assert "cargo test --no-run" in result.stdout
    for package in packages[1::2]:
        assert f"--package {package}" in result.stdout


def test_win_test_rejects_unknown_l1_set() -> None:
    result = subprocess.run(
        ["bash", str(SCRIPT), "--l1-set", "s2_cargo", "--dry-run"],
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 2
    assert "不支援的 L1 cargo 集合 s2_cargo" in result.stderr


def test_daemon_entry_builds_formal_lifecycle_products_from_clean_target(tmp_path: Path) -> None:
    """以假 cargo／collector 跑完整 shell 接線；不建置或啟動 Windows 程式。"""
    root = tmp_path / "checkout"
    scripts = root / "scripts/rust"
    scripts.mkdir(parents=True)
    shutil.copyfile(SCRIPT, scripts / "win-test.sh")
    (scripts / "check_cfg_boundary.py").write_text("", encoding="utf-8")
    (scripts / "cargo_l1_results.py").write_text(
        "import json, os, pathlib, sys\n"
        "pathlib.Path(os.environ['BUILD_CAPTURE']).write_text(json.dumps({'SW_WIN_LIFECYCLE_FILES': os.environ.get('SW_WIN_LIFECYCLE_FILES', '')}))\n"
        "a = sys.argv\n"
        "pathlib.Path(a[a.index('--out')+1]).write_text(json.dumps({'finished': True, 'exit_code': 0}))\n"
        "pathlib.Path(a[a.index('--summary-out')+1]).write_text(json.dumps({'exes': [{'failed': 0, 'exit': 0}]}))\n",
        encoding="utf-8",
    )
    # 既有 handoff_stop 依賴；本回歸只新增 lifecycle 的正式 CLI／daemon 建置要求。
    for name in ("bundle", "base-bundle"):
        (root / "target/s2-par/gpz/prereqs" / name).mkdir(parents=True)
    bindir = tmp_path / "bin"
    bindir.mkdir()
    cargo = bindir / "cargo"
    cargo.write_text(
        "#!/usr/bin/env python3\n"
        "import json, os, pathlib, sys\n"
        "a = sys.argv[1:]\n"
        "with open(os.environ['CARGO_CAPTURE'], 'a') as f: f.write(json.dumps(a)+'\\n')\n"
        "out = pathlib.Path(os.environ['CARGO_TARGET_DIR']) / 'x86_64-pc-windows-gnu/debug'\n"
        "out.mkdir(parents=True, exist_ok=True)\n"
        "for i, x in enumerate(a):\n"
        "    if x == '--bin': (out / (a[i+1]+'.exe')).write_text(json.dumps(a))\n",
        encoding="utf-8",
    )
    cargo.chmod(0o755)
    capture = tmp_path / "env.json"
    cargo_capture = tmp_path / "cargo.jsonl"
    clean = {k: v for k, v in os.environ.items() if not k.startswith(("SW_WIN_", "SW_TEST_"))}
    clean.update(PATH=str(bindir) + os.pathsep + os.environ["PATH"], WSL_DISTRO_NAME="mock",
                 CARGO_TARGET_DIR=str(tmp_path / "clean-target"), BUILD_CAPTURE=str(capture),
                 CARGO_CAPTURE=str(cargo_capture))
    out = subprocess.run(["bash", str(scripts / "win-test.sh"), "--package", "sw-daemon"],
                         env=clean, text=True, capture_output=True, timeout=60, check=False)
    assert out.returncode == 0, out.stdout + out.stderr
    captured = json.loads(capture.read_text())
    products = captured.get("SW_WIN_LIFECYCLE_FILES", "").split(":")
    assert {Path(p).name for p in products} == {"serialwrap.exe", "serialwrapd.exe"}
    for product in products:
        args = json.loads(Path(product).read_text())
        assert "test-fakes" not in args
        assert "--locked" in args
        assert "--no-default-features" in args
        assert Path(product).is_relative_to(tmp_path / "clean-target")
