"""黑箱沙箱入口的 ci-thin bundle pair 選取與清理回歸。"""
from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import tarfile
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
    shutil.copyfile(
        REPO / "scripts" / "rust" / "ci_thin_bundle_pair_plugin.py",
        repo / "scripts" / "rust" / "ci_thin_bundle_pair_plugin.py",
    )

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

    pair_tests = repo / "tests" / "contract_blackbox"
    (pair_tests / "conftest.py").write_text(
        "import pytest\n\n"
        "@pytest.fixture\n"
        "def update_bundles():\n"
        "    return {}\n",
        encoding="utf-8",
    )
    (pair_tests / "test_cli_mgmt_update.py").write_text(
        "import pytest\n\n"
        "pytestmark = pytest.mark.posix_only\n\n"
        "@pytest.mark.rust_only\n"
        "def test_update_rollback_ab_isolated(update_bundles):\n"
        "    pass\n\n"
        "def test_fresh_install_blackbox():\n"
        "    pass\n",
        encoding="utf-8",
    )
    (pair_tests / "test_s24_update_rollback.py").write_text(
        "import pytest\n\n"
        "pytestmark = pytest.mark.posix_only\n\n"
        "@pytest.mark.parametrize('stage', ['before_probe', 'after_probe'])\n"
        "@pytest.mark.posix_pty\n"
        "def test_rollback_refuses_while_push(stage, update_bundles):\n"
        "    pass\n\n"
        "@pytest.mark.parametrize('phase', ['update', 'rollback'])\n"
        "def test_rollback_force_refuses_while_flashing(phase, update_bundles):\n"
        "    pass\n",
        encoding="utf-8",
    )
    (pair_tests / "test_cli_mgmt_l15.py").write_text(
        "import pytest\n\n"
        "pytestmark = pytest.mark.posix_only\n\n"
        "@pytest.mark.case\n"
        "def test_update_busy_l15_zero_tx(update_bundles):\n"
        "    pass\n",
        encoding="utf-8",
    )
    (pair_tests / "test_blackbox_sandbox_pair.py").write_text(
        "def test_unrelated_case():\n"
        "    pass\n",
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
        ".",
        "tests/..",
        "@repo-root",
        PAIR_FILES[0] + "::test_update_rollback_ab_isolated",
        PAIR_FILES[0],
        PAIR_FILES[1],
        PAIR_FILES[2],
    ],
    ids=[
        "tests-dir", "blackbox-dir", "repo-root", "repo-root-alias", "absolute-repo-root",
        "update-node", "update-file", "rollback-file", "l15-file",
    ],
)
def test_directory_and_pair_file_selection_prepares_bundle_pair(sandbox_probe, selector):
    script = sandbox_probe[0]
    if selector == "@repo-root":
        selector = str(script.parents[2])
    result, _script, _env, prep_count, capture = _run_sandbox(
        sandbox_probe, "python3", "-m", "pytest", "-q", selector
    )

    assert result.returncode == 0, result.stdout + result.stderr
    assert prep_count.read_text(encoding="utf-8").splitlines() == ["prepared"]
    assert capture.read_text(encoding="utf-8").splitlines()[-1] == "pair-present"


@pytest.mark.parametrize(
    ("selector", "extra_args"),
    [
        (PAIR_FILES[0] + "::test_fresh_install_blackbox", ()),
        (
            PAIR_FILES[0] + "::test_update_rollback_ab_isolated",
            ("--deselect", PAIR_FILES[0] + "::test_update_rollback_ab_isolated"),
        ),
        (
            PAIR_FILES[1] + "::test_rollback_force_refuses_while_flashing[update]",
            (
                "--deselect",
                PAIR_FILES[1] + "::test_rollback_force_refuses_while_flashing[update]",
            ),
        ),
    ],
    ids=["single-bundle-node", "deselected-pair-node", "deselected-parameterized-pair-node"],
)
def test_node_selection_without_selected_pair_does_not_prepare(sandbox_probe, selector, extra_args):
    result, _script, _env, prep_count, capture = _run_sandbox(
        sandbox_probe, "pytest", "-q", *extra_args, selector
    )

    assert result.returncode == 0, result.stdout + result.stderr
    assert not prep_count.exists()
    assert capture.read_text(encoding="utf-8").splitlines()[-1] == "pair-absent"


@pytest.mark.parametrize(
    ("selector", "keyword"),
    [
        (PAIR_FILES[0] + "::test_update_rollback_ab_isolated", "rust_only"),
        (PAIR_FILES[1] + "::test_rollback_refuses_while_push[before_probe]", "posix_pty"),
        (PAIR_FILES[2] + "::test_update_busy_l15_zero_tx", "case"),
    ],
    ids=["rust-only-marker", "resource-marker", "case-marker"],
)
def test_keyword_marker_selection_prepares_bundle_pair(sandbox_probe, selector, keyword):
    result, _script, _env, prep_count, capture = _run_sandbox(
        sandbox_probe, "pytest", "-q", "-k", keyword, selector
    )

    assert result.returncode == 0, result.stdout + result.stderr
    assert prep_count.read_text(encoding="utf-8").splitlines() == ["prepared"]
    assert capture.read_text(encoding="utf-8").splitlines()[-1] == "pair-present"


@pytest.mark.parametrize(
    ("selector", "markexpr"),
    [
        (PAIR_FILES[0] + "::test_update_rollback_ab_isolated", "rust_only"),
        (PAIR_FILES[1] + "::test_rollback_refuses_while_push[before_probe]", "posix_pty"),
        (PAIR_FILES[2] + "::test_update_busy_l15_zero_tx", "case"),
    ],
    ids=["rust-only-marker", "resource-marker", "case-marker"],
)
def test_marker_expression_selection_prepares_bundle_pair(sandbox_probe, selector, markexpr):
    result, _script, _env, prep_count, capture = _run_sandbox(
        sandbox_probe, "pytest", "-q", "-m", markexpr, selector
    )

    assert result.returncode == 0, result.stdout + result.stderr
    assert prep_count.read_text(encoding="utf-8").splitlines() == ["prepared"]
    assert capture.read_text(encoding="utf-8").splitlines()[-1] == "pair-present"


@pytest.mark.parametrize(
    ("path", "deselected_node"),
    [
        (PAIR_FILES[0], "test_fresh_install_blackbox"),
        (PAIR_FILES[1], "test_rollback_force_refuses_while_flashing[update]"),
    ],
    ids=["single-bundle-node", "one-parameterized-pair-case"],
)
def test_partial_node_deselect_keeps_remaining_pair_nodes_prepared(
    sandbox_probe,
    path,
    deselected_node,
):
    result, _script, _env, prep_count, capture = _run_sandbox(
        sandbox_probe,
        "pytest",
        "-q",
        "--deselect",
        f"{path}::{deselected_node}",
        path,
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
        ("pytest", "-q", "-m", "rust_only and not posix_only", PAIR_FILES[0]),
        ("pytest", "-q", "-k", "fresh_install", PAIR_FILES[0]),
    ],
    ids=[
        "deselected-module", "filename-is-not-test-selection", "unrelated-node",
        "memory-only", "marker-no-pair", "keyword-no-pair",
    ],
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


def test_sigterm_during_old_bundle_build_leaves_checkout_version_unchanged(tmp_path: Path):
    """舊版建置被終止時，舊版來源只能改寫隔離快照中的 VERSION。"""
    import prepare_v051_ci_thin_bundles as bundle_prep

    source = tmp_path / "source"
    target = tmp_path / "cargo-target"
    output = target / "pair"
    paths = [
        source / "VERSION",
        source / "scripts" / "rust" / "mkbundle.sh",
        source / "scripts" / "rust" / "blackbox_sandbox.sh",
        source / "tests" / "contract_blackbox" / "prepare_v051_ci_thin_bundles.py",
        source / "tests" / "contract_blackbox" / "bb_l15.py",
        source / "tests" / "contract_blackbox" / "test_cli_mgmt_update.py",
        source / "tests" / "contract_blackbox" / "test_v051_ci_thin_bundle_pairing.py",
    ]
    for path in paths:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("0.5.1\n" if path.name == "VERSION" else "fixture\n", encoding="utf-8")
    child = os.fork()
    if child == 0:
        signal.signal(signal.SIGTERM, signal.SIG_DFL)
        try:
            bundle_prep.ROOT = source
            bundle_prep.__file__ = str(source / "tests" / "contract_blackbox" / "prepare_v051_ci_thin_bundles.py")
            bundle_prep.cargo_target_dir = lambda: target

            def fake_run(command, *, cwd, env, timeout=900):
                if command == ["git", "rev-parse", "HEAD"]:
                    return "source-head\n"
                if command == ["git", "rev-parse", "source-head:contracts"]:
                    return "contract-tree\n"
                if command == ["git", "log", "-1", "--format=%ct", "source-head"]:
                    return "1700000000\n"
                if command[:3] == ["git", "status", "--porcelain"]:
                    return ""
                if command[:2] == ["git", "archive"]:
                    archive_path = Path(next(value.split("=", 1)[1] for value in command if value.startswith("--output=")))
                    with tarfile.open(archive_path, "w") as archive:
                        for path in paths:
                            archive.add(path, arcname=path.relative_to(source).as_posix())
                    return ""
                if "--version-override" in command:
                    os.kill(os.getpid(), signal.SIGTERM)
                return ""

            bundle_prep._run = fake_run
            bundle_prep.prepare_pair(output)
        except BaseException as error:
            os.write(2, f"SIGTERM probe child failed before signal: {error!r}\n".encode())
            os._exit(97)
        os._exit(0)

    _waited, status = os.waitpid(child, 0)
    assert os.WIFSIGNALED(status) and os.WTERMSIG(status) == signal.SIGTERM
    assert (source / "VERSION").read_bytes() == b"0.5.1\n"
