"""黑箱沙箱入口的 ci-thin bundle pair 選取與清理回歸。"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]

REPO = Path(__file__).resolve().parents[2]
SANDBOX_SCRIPT = REPO / "scripts" / "rust" / "blackbox_sandbox.sh"
PAIR_FILES = (
    "tests/contract_blackbox/test_cli_mgmt_update.py",
    "tests/contract_blackbox/test_s24_update_rollback.py",
    "tests/contract_blackbox/test_cli_mgmt_l15.py",
)


@pytest.fixture
def sandbox_probe(tmp_path: Path) -> tuple[Path, dict[str, str], Path, Path]:
    """建立使用假準備器與假 bwrap 的入口副本，不啟動產品或裝置。"""
    repo = tmp_path / "checkout"
    script = repo / "scripts" / "rust" / "blackbox_sandbox.sh"
    script.parent.mkdir(parents=True)
    shutil.copyfile(SANDBOX_SCRIPT, script)

    preparer = repo / "tests" / "contract_blackbox" / "prepare_v051_ci_thin_bundles.py"
    preparer.parent.mkdir(parents=True)
    preparer.write_text(
        "import json, pathlib, sys\n"
        "root = pathlib.Path(sys.argv[sys.argv.index('--out-root') + 1])\n"
        "root.mkdir(parents=True, exist_ok=True)\n"
        "for name in ('bundle-old', 'bundle-new'):\n"
        "    (root / name).mkdir()\n"
        "(root / 'bundle-pair.json').write_text(json.dumps({'source_sha256': {'probe': 'a'*64}, "
        "'old': {'manifest_sha256': 'b'*64}, 'new': {'manifest_sha256': 'c'*64}}))\n"
        "with open(__import__('os').environ['SW_TEST_PREP_COUNT'], 'a') as stream:\n"
        "    stream.write('prepared\\n')\n"
        "print(json.dumps({'prepared': True}))\n",
        encoding="utf-8",
    )

    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    fake_bwrap = fake_bin / "bwrap"
    fake_bwrap.write_text(
        "#!/usr/bin/env bash\n"
        "set -eu\n"
        "printf '%s\\n' \"${SW_G5_BUNDLE_OLD:-}\" \"${SW_G5_BUNDLE_NEW:-}\" > \"$SW_TEST_CAPTURE\"\n"
        "if [[ -n \"${SW_G5_BUNDLE_OLD:-}\" && -n \"${SW_G5_BUNDLE_NEW:-}\" && "
        "-d \"${SW_G5_BUNDLE_OLD:-/missing}\" && -d \"${SW_G5_BUNDLE_NEW:-/missing}\" ]]; then\n"
        "  printf 'pair-present\\n' >> \"$SW_TEST_CAPTURE\"\n"
        "else\n"
        "  printf 'pair-absent\\n' >> \"$SW_TEST_CAPTURE\"\n"
        "fi\n"
        "exit \"${SW_TEST_BWRAP_RC:-0}\"\n",
        encoding="utf-8",
    )
    fake_bwrap.chmod(0o755)

    prep_count = tmp_path / "prep-count.txt"
    capture = tmp_path / "capture.txt"
    env = dict(os.environ)
    env.update(
        {
            "CARGO_TARGET_DIR": str(tmp_path / "cargo-target"),
            "PATH": f"{fake_bin}:{os.environ.get('PATH', '')}",
            "SW_TEST_PREP_COUNT": str(prep_count),
            "SW_TEST_CAPTURE": str(capture),
        }
    )
    return script, env, prep_count, capture


def _run_sandbox(
    sandbox_probe: tuple[Path, dict[str, str], Path, Path],
    *command: str,
    extra_env: dict[str, str] | None = None,
) -> tuple[subprocess.CompletedProcess[str], Path, dict[str, str], Path, Path]:
    script, env, prep_count, capture = sandbox_probe
    child_env = dict(env)
    child_env.update(extra_env or {})
    result = subprocess.run(
        ["bash", str(script), *command],
        cwd=script.parents[2],
        env=child_env,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    return result, script, child_env, prep_count, capture


@pytest.mark.parametrize(
    "selector",
    [
        "tests",
        "tests/contract_blackbox",
        PAIR_FILES[0],
        PAIR_FILES[1],
        PAIR_FILES[2],
    ],
    ids=["tests-dir", "blackbox-dir", "update-file", "rollback-file", "l15-file"],
)
def test_directory_and_pair_file_selection_prepares_bundle_pair(sandbox_probe, selector):
    result, _script, _env, prep_count, capture = _run_sandbox(
        sandbox_probe, "python3", "-m", "pytest", "-q", selector
    )

    assert result.returncode == 0, result.stdout + result.stderr
    assert prep_count.read_text(encoding="utf-8").splitlines() == ["prepared"]
    assert capture.read_text(encoding="utf-8").splitlines()[-1] == "pair-present"


def test_collect_only_does_not_prepare_bundle_pair(sandbox_probe):
    result, _script, _env, prep_count, capture = _run_sandbox(
        sandbox_probe,
        "python3",
        "-m",
        "pytest",
        "--collect-only",
        "tests/contract_blackbox/test_cli_mgmt_update.py",
    )

    assert result.returncode == 0, result.stdout + result.stderr
    assert not prep_count.exists()
    assert capture.read_text(encoding="utf-8").splitlines()[-1] == "pair-absent"


@pytest.mark.parametrize(
    "command",
    [
        (
            "pytest",
            "-q",
            "--deselect",
            "tests/contract_blackbox/test_cli_mgmt_update.py",
            "tests/contract_blackbox/test_cli_mgmt_update.py",
        ),
        ("python3", "-c", "print('tests/contract_blackbox/test_cli_mgmt_update.py')"),
        ("pytest", "-q", "tests/contract_blackbox/test_blackbox_sandbox_pair.py"),
        ("pytest", "-q", "-m", "memory_only", PAIR_FILES[0]),
    ],
    ids=["deselected-module", "filename-is-not-test-selection", "unrelated-node", "memory-only"],
)
def test_deselected_or_non_pair_commands_do_not_prepare_bundle_pair(sandbox_probe, command):
    result, _script, _env, prep_count, capture = _run_sandbox(sandbox_probe, *command)

    assert result.returncode == 0, result.stdout + result.stderr
    assert not prep_count.exists()
    assert capture.read_text(encoding="utf-8").splitlines()[-1] == "pair-absent"


@pytest.mark.parametrize("runner_rc", [0, 17], ids=["success", "failure"])
def test_automatic_pair_is_removed_and_small_report_is_retained(sandbox_probe, runner_rc):
    result, _script, env, prep_count, capture = _run_sandbox(
        sandbox_probe,
        "pytest",
        "-q",
        PAIR_FILES[1],
        extra_env={"SW_TEST_BWRAP_RC": str(runner_rc)},
    )

    assert result.returncode == runner_rc, result.stdout + result.stderr
    assert prep_count.read_text(encoding="utf-8").splitlines() == ["prepared"]
    old_bundle, new_bundle, state = capture.read_text(encoding="utf-8").splitlines()
    assert state == "pair-present"
    assert not Path(old_bundle).exists()
    assert not Path(new_bundle).exists()
    reports = list((Path(env["CARGO_TARGET_DIR"]) / "v051-ci-thin" / "sandbox-evidence").glob("*.json"))
    assert len(reports) == 1
    report = json.loads(reports[0].read_text(encoding="utf-8"))
    assert report["test_exit_status"] == runner_rc
    assert report["source_sha256"]
    assert report["bundle_manifest_sha256"]


def test_explicit_keep_retains_automatic_pair(sandbox_probe):
    result, _script, _env, prep_count, capture = _run_sandbox(
        sandbox_probe,
        "pytest",
        "-q",
        PAIR_FILES[1],
        extra_env={"SW_G5_KEEP_BUNDLE_PAIR": "1"},
    )

    assert result.returncode == 0, result.stdout + result.stderr
    assert prep_count.read_text(encoding="utf-8").splitlines() == ["prepared"]
    old_bundle, new_bundle, state = capture.read_text(encoding="utf-8").splitlines()
    assert state == "pair-present"
    assert Path(old_bundle).is_dir()
    assert Path(new_bundle).is_dir()
