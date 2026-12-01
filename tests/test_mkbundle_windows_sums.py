"""Windows bundle 驗證工具的內層 SHA256SUMS 解析：重複列與格式錯誤都不得靜默放行。"""
from __future__ import annotations

import importlib.util
from pathlib import Path
import subprocess
import sys

import pytest

pytestmark = [pytest.mark.core_portable]

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = Path(__file__).resolve().parent.parent / "scripts" / "rust" / "mkbundle_windows.py"
COMPONENT_DIGEST_SCRIPT = SCRIPT.with_name("com0com_digest.py")
COMPONENT_FIXTURE = REPO_ROOT / "crates/sw-cli/tests/fixtures/com0com-component"
DIGEST_A = "a" * 64
DIGEST_B = "b" * 64
COM0COM_GOLDEN = "ef755b785ab0a74b07bf413f2c0126146340b386d6a9802c95755e2b580a1a63"


def _module():
    spec = importlib.util.spec_from_file_location("mkbundle_windows", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@pytest.mark.memory_only
def test_valid_lines_are_parsed() -> None:
    listed, errors = _module().parse_sha256sums(f"{DIGEST_A}  bin/a.exe\n{DIGEST_B}  py/b.py\n")
    assert errors == []
    assert listed == {"bin/a.exe": DIGEST_A, "py/b.py": DIGEST_B}


@pytest.mark.memory_only
def test_duplicate_path_is_rejected() -> None:
    _listed, errors = _module().parse_sha256sums(f"{DIGEST_A}  bin/a.exe\n{DIGEST_B}  bin/a.exe\n")
    assert any("重複" in error and "bin/a.exe" in error for error in errors), errors


@pytest.mark.memory_only
@pytest.mark.parametrize(
    "line",
    [
        "not-a-digest  bin/a.exe",
        f"{DIGEST_A} bin/a.exe",
        f"{DIGEST_A.upper()}  bin/a.exe",
        f"{DIGEST_A[:-1]}  bin/a.exe",
        DIGEST_A,
    ],
)
def test_malformed_line_is_rejected(line: str) -> None:
    listed, errors = _module().parse_sha256sums(f"{line}\n")
    assert errors, line
    assert "bin/a.exe" not in listed


@pytest.mark.memory_only
@pytest.mark.parametrize("path", ["../evil", "/etc/passwd", "bin\\a.exe"])
def test_illegal_path_is_rejected(path: str) -> None:
    _listed, errors = _module().parse_sha256sums(f"{DIGEST_A}  {path}\n")
    assert any("路徑不合法" in error for error in errors), path


@pytest.mark.process_rpc
def test_com0com_component_digest_matches_rust_golden() -> None:
    fixture_files = sorted(path for path in COMPONENT_FIXTURE.rglob("*") if path.is_file())
    for path in fixture_files:
        relative = path.relative_to(REPO_ROOT).as_posix()
        filtered = subprocess.run(
            [
                "git",
                "-c",
                "core.autocrlf=true",
                "cat-file",
                "--filters",
                f"--path={relative}",
                f"HEAD:{relative}",
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            check=False,
        )
        assert filtered.returncode == 0, filtered.stderr.decode("utf-8", errors="replace")
        assert b"\r\n" not in filtered.stdout, f"Windows checkout 會轉換 fixture 行尾：{relative}"

    result = subprocess.run(
        [sys.executable, str(COMPONENT_DIGEST_SCRIPT), str(COMPONENT_FIXTURE), "optional/com0com/"],
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == COM0COM_GOLDEN
