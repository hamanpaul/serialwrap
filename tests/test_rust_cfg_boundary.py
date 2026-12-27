from __future__ import annotations

import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "rust" / "check_cfg_boundary.py"
pytestmark = [pytest.mark.core_portable, pytest.mark.process_rpc]


def _run(root: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--root", str(root)],
        capture_output=True,
        text=True,
        check=False,
    )


def _crate(tmp: Path, name: str, rel: str, body: str) -> None:
    f = tmp / "crates" / name / rel
    f.parent.mkdir(parents=True, exist_ok=True)
    f.write_text(body, encoding="utf-8")
    toml = tmp / "crates" / name / "Cargo.toml"
    if not toml.exists():
        toml.write_text(
            f'[package]\nname = "{name}"\nversion = "0.0.0"\n', encoding="utf-8"
        )


@pytest.mark.skipif(not (ROOT / "crates").is_dir(), reason="crates/ 尚未建立")
def test_repo_clean():
    r = _run(ROOT)
    assert r.returncode == 0, r.stdout + r.stderr


_FORBIDDEN_CASES = [
    ("src", "#[cfg(unix)]\nfn a() {}\n", "cfg-predicate"),
    ("src", "#[cfg(windows)]\nfn a() {}\n", "cfg-predicate"),
    ("src", '#[cfg(target_os = "linux")]\nfn a() {}\n', "cfg-predicate"),
    ("src", '#![cfg(target_family = "unix")]\n', "cfg-predicate"),
    ("src", "#[cfg_attr(unix, allow(dead_code))]\nfn a() {}\n", "cfg-predicate"),
    ("src", "fn a() { if cfg!(windows) {} }\n", "cfg-predicate"),
    ("src", "#[cfg(all(test, unix))]\nfn a() {}\n", "cfg-predicate"),
    ("src", "#[cfg(debug_assertions)]\nfn a() {}\n", "cfg-predicate"),
    ("src", '#[cfg(feature = "other")]\nfn a() {}\n', "cfg-predicate"),
    ("src", "use std::os::unix::ffi::OsStrExt;\n", "os-module"),
    ("src", "fn a() { unsafe { libc::getpid(); } }\n", "ffi-crate"),
    ("src", "use windows_sys::Win32::Foundation::HANDLE;\n", "ffi-crate"),
    ("tests", "#[cfg(unix)]\nfn a() {}\n", "cfg-predicate"),
    ("tests", "#[cfg(windows)]\nfn a() {}\n", "cfg-predicate"),
    ("tests", '#[cfg(target_os = "linux")]\nfn a() {}\n', "cfg-predicate"),
    ("tests", '#![cfg(target_family = "unix")]\n', "cfg-predicate"),
    ("tests", "#[cfg_attr(unix, allow(dead_code))]\nfn a() {}\n", "cfg-predicate"),
    ("tests", "fn a() { if cfg!(windows) {} }\n", "cfg-predicate"),
    # OD-95：整合測試允許 #[cfg(all(test, unix))]，故排除 (tests, #[cfg(all(test, unix))], cfg-predicate)
    ("tests", "#[cfg(debug_assertions)]\nfn a() {}\n", "cfg-predicate"),
    ("tests", '#[cfg(feature = "other")]\nfn a() {}\n', "cfg-predicate"),
    ("tests", "use std::os::unix::ffi::OsStrExt;\n", "os-module"),
    ("tests", "fn a() { unsafe { libc::getpid(); } }\n", "ffi-crate"),
    ("tests", "use windows_sys::Win32::Foundation::HANDLE;\n", "ffi-crate"),
]


@pytest.mark.parametrize("subdir, snippet, rule", _FORBIDDEN_CASES)
def test_detects_forbidden(tmp_path, subdir, snippet, rule):
    _crate(tmp_path, "sw-cli", f"{subdir}/bad.rs", snippet)
    r = _run(tmp_path)
    assert r.returncode == 1
    assert f"crates/sw-cli/{subdir}/bad.rs:" in r.stdout
    assert f": {rule}: " in r.stdout


@pytest.mark.parametrize(
    "snippet",
    [
        "#[cfg(test)]\nmod t {}\n",
        '#[cfg(feature = "test-fakes")]\npub mod fakes {}\n',
        '#[cfg(all(test, feature = "test-fakes"))]\nmod t {}\n',
        "#[cfg(not(test))]\nfn a() {}\n",
    ],
)
def test_allows_test_and_fakes(tmp_path, snippet):
    _crate(tmp_path, "sw-cli", "src/ok.rs", snippet)
    assert _run(tmp_path).returncode == 0


def test_rejects_platform_cfg_in_named_mgmt_layout_tests(tmp_path):
    _crate(
        tmp_path,
        "sw-cli",
        "tests/mgmt_layout.rs",
        """#[cfg(unix)]
#[test]
fn mkbundle_respects_cargo_target_dir_override() {
    use std::os::unix::fs::PermissionsExt;
}
#[cfg(unix)]
#[test]
fn real_mkbundle_dev_output_verifies() {}
#[cfg(windows)]
#[test]
fn windows_switch_running_exe_rename() {}
""",
    )
    r = _run(tmp_path)
    assert r.returncode == 1
    assert r.stdout.count(": cfg-predicate: ") == 3


def test_native_test_allowlist_does_not_allow_other_cfg(tmp_path):
    _crate(
        tmp_path,
        "sw-cli",
        "tests/mgmt_layout.rs",
        "#[cfg(windows)]\n#[test]\nfn unrelated_windows_test() {}\n",
    )
    r = _run(tmp_path)
    assert r.returncode == 1
    assert ": cfg-predicate: #[cfg(windows)]" in r.stdout


def test_od95_allows_posix_gate_only_in_integration_tests(tmp_path):
    """OD-95：整合測試可用 POSIX 條件從 Windows 收集結果排除。"""
    snippet = "#[cfg(all(test, unix))]\n#[test]\nfn posix_only_case() {}\n"
    _crate(tmp_path, "sw-cli", "tests/posix_only.rs", snippet)
    allowed = _run(tmp_path)
    assert allowed.returncode == 0, allowed.stdout + allowed.stderr

    _crate(tmp_path, "sw-cli", "src/posix_only.rs", snippet)
    rejected = _run(tmp_path)
    assert rejected.returncode == 1
    assert "crates/sw-cli/src/posix_only.rs:" in rejected.stdout
    assert "crates/sw-cli/tests/posix_only.rs:" not in rejected.stdout


def test_od95_does_not_allow_other_test_platform_gates(tmp_path):
    """OD-95：除了 unix 與 WN7 核准的 windows 兩種精確寫法，整合測試檔仍不得使用其他平台條件。"""
    gates = ['target_os = "linux"', 'target_os = "macos"', 'target_family = "windows"', 'target_env = "msvc"', 'not(windows)']
    for i, gate in enumerate(gates):
        _crate(tmp_path, "sw-cli", f"tests/other_{i}.rs", f"#[cfg(all(test, {gate}))]\nfn other() {{}}\n")
    r = _run(tmp_path)
    assert r.returncode == 1
    for i, gate in enumerate(gates):
        assert f"crates/sw-cli/tests/other_{i}.rs:" in r.stdout, gate


def test_wn7_allows_exact_windows_gate_in_nested_integration_test(tmp_path):
    """WN7：只新增與 POSIX 對稱的整合測試例外。"""
    _crate(tmp_path, "sw-cli", "tests/nested/windows_only.rs", "#[cfg(all(test, windows))]\nfn windows_only() {}\n")
    r = _run(tmp_path)
    assert r.returncode == 0, r.stdout + r.stderr


def test_pal_exempt(tmp_path):
    _crate(
        tmp_path,
        "sw-pal",
        "src/sysenv/posix.rs",
        "#[cfg(unix)]\nuse libc::getpid;\n",
    )
    assert _run(tmp_path).returncode == 0


def test_build_script_and_target_section(tmp_path):
    _crate(tmp_path, "sw-proto", "build.rs", "fn main() {}\n")
    (tmp_path / "crates" / "sw-proto" / "Cargo.toml").write_text(
        '[package]\nname = "sw-proto"\nversion = "0.0.0"\n[target.\'cfg(unix)\'.dependencies]\nlibc = "0.2"\n',
        encoding="utf-8",
    )
    r = _run(tmp_path)
    assert r.returncode == 1
    assert ": build-script: " in r.stdout and ": target-section: " in r.stdout


@pytest.mark.parametrize("subdir", ["src", "benches", "examples"])
def test_wn7_rejects_windows_gate_outside_integration_tests(tmp_path, subdir):
    _crate(tmp_path, "sw-cli", f"{subdir}/bad.rs", "#[cfg(all(test, windows))]\nfn a() {}\n")
    assert _run(tmp_path).returncode == 1


@pytest.mark.parametrize("snippet", [
    "#[cfg(all(windows, test))]",
    "#[cfg(all(test,windows))]",
    "#[cfg(all(test, windows,))]",
    "# [cfg(all(test, windows))]",
    "#![cfg(all(test, windows))]",
    "#[cfg(any(test, windows))]",
    "#[cfg(all(test, not(unix)))]",
    "#[cfg(all(test, windows, feature = \"test-fakes\"))]",
    "#[cfg_attr(all(test, windows), allow(dead_code))]",
    "fn a() { if cfg!(all(test, windows)) {} }",
])
def test_wn7_rejects_other_windows_spellings(tmp_path, snippet):
    _crate(tmp_path, "sw-cli", "tests/bad.rs", snippet + "\n")
    assert _run(tmp_path).returncode == 1
