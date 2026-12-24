"""ci-thin 雙版本 bundle manifest 指標的回歸測試。"""
from __future__ import annotations

import json
import os
import re
import subprocess
import tarfile

import pytest

import prepare_v051_ci_thin_bundles as bundle_prep

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]


def test_stale_current_release_pointer_is_rejected(tmp_path, monkeypatch):
    """current-release.json 指向錯版時，即使版本目錄內容正確也必須拒絕。"""
    expected = "0.4.1"
    bundle = tmp_path / "bundle"
    version_root = bundle / "versions" / expected
    cli = bundle / "bin" / "serialwrap"
    daemon = version_root / "bin" / "serialwrapd"
    cli.parent.mkdir(parents=True)
    daemon.parent.mkdir(parents=True)
    cli.write_text("stub cli\n", encoding="utf-8")
    daemon.write_text("stub daemon\n", encoding="utf-8")
    manifest = {
        "bundle_version": expected,
        "components": {
            "cli": {"version": expected},
            "daemon": {"version": expected},
        },
        "pairing": {
            "rule": "exact",
            "cli_version": expected,
            "daemon_version": expected,
        },
    }
    (version_root / "release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    (bundle / "bin" / "current-release.json").write_text(
        json.dumps({"bundle_version": "0.5.0"}), encoding="utf-8"
    )

    monkeypatch.setattr(bundle_prep.os, "access", lambda _path, _mode: True)

    def fake_run(command, **_kwargs):
        if command[0] == str(cli):
            return subprocess.CompletedProcess(command, 0, f"serialwrap {expected}\n", "")
        return subprocess.CompletedProcess(command, 0, f"{expected}\n", "")

    monkeypatch.setattr(bundle_prep.subprocess, "run", fake_run)

    with pytest.raises(AssertionError, match="current-release.*版本"):
        bundle_prep.verify_bundle(bundle, expected, target_dir=tmp_path)


def test_prepare_pair_uses_version_override_without_creating_worktree(tmp_path, monkeypatch):
    """舊版 daemon 由 HEAD 的隔離快照建置，不改寫目前 checkout 的 VERSION。"""
    from pathlib import Path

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
        # newline="\n"：Windows 文字模式會寫成 CRLF，而下方以 bytes 核對 LF。
        path.write_text("0.5.1\n" if path.name == "VERSION" else "fixture\n", encoding="utf-8", newline="\n")
    monkeypatch.setattr(bundle_prep, "ROOT", source)
    monkeypatch.setattr(
        bundle_prep,
        "__file__",
        str(source / "tests" / "contract_blackbox" / "prepare_v051_ci_thin_bundles.py"),
    )
    monkeypatch.setenv("CARGO_TARGET_DIR", str(target))
    commands = []
    fail_old_build = False

    def fake_run(command, *, cwd, env, timeout=900):
        nonlocal fail_old_build
        commands.append((list(command), cwd))
        if command == ["git", "rev-parse", "HEAD"]:
            return "clean-commit\n"
        elif command == ["git", "rev-parse", "clean-commit:contracts"]:
            return "contract-tree\n"
        elif command == ["git", "log", "-1", "--format=%ct", "clean-commit"]:
            return "1700000000\n"
        elif command[:2] == ["git", "archive"]:
            archive_path = Path(next(value.split("=", 1)[1] for value in command if value.startswith("--output=")))
            with tarfile.open(archive_path, "w") as archive:
                for path in paths:
                    archive.add(path, arcname=path.relative_to(source).as_posix())
        elif command == ["cargo", "clean", "-p", "sw-proto"]:
            assert env["CARGO_TARGET_DIR"] == str(target)
        elif "--version-override" in command:
            isolated_source = Path(cwd)
            assert isolated_source != source
            assert isolated_source.is_relative_to(target)
            assert not (isolated_source / ".git").exists()
            assert (isolated_source / "VERSION").read_bytes() == b"0.4.1\n"
            assert (source / "VERSION").read_bytes() == b"0.5.1\n"
            shim_path = Path(env["PATH"].split(os.pathsep)[0]) / "git"
            assert shim_path.is_file() and os.access(shim_path, os.X_OK)
            if os.name == "posix":  # 替身 git 必須答得出 mkbundle.sh 對來源的每一個查詢，新增查詢時這裡先紅
                answers = {"rev-parse HEAD": "clean-commit", "rev-parse HEAD:contracts": "contract-tree",
                           "log -1 --format=%ct HEAD": "1700000000"}
                mkbundle = (Path(__file__).resolve().parents[2] / "scripts" / "rust" / "mkbundle.sh").read_text(encoding="utf-8")
                queries = {" ".join(q.split()) for q in re.findall(r'git -C "\$REPO_ROOT" ([^)|&;\n]+?)(?: 2>[^)\n]*)?\)', mkbundle)}
                queries.discard("status --porcelain --untracked-files=all")  # 只有 --release-bundle 會查；舊版以 --dev 建
                assert queries == set(answers), queries
                for query in queries:
                    asked = subprocess.run([str(shim_path), "-C", str(isolated_source), *query.split()],
                                           capture_output=True, text=True, check=False)
                    assert (asked.returncode, asked.stdout.strip()) == (0, answers[query]), (query, asked.stderr)
            if fail_old_build:
                raise RuntimeError("fixture old build failed")
        elif "--out" in command:
            Path(command[command.index("--out") + 1]).mkdir(parents=True, exist_ok=True)
        return ""

    def fake_build(repo, cargo_target, bundle_out):
        commands.append((["mock-current-build"], repo))
        bundle_out.mkdir(parents=True, exist_ok=True)
        return ["mock-current-build", str(repo), str(cargo_target), str(bundle_out)]

    monkeypatch.setattr(bundle_prep, "_run", fake_run)
    monkeypatch.setattr(bundle_prep, "_build_bundle", fake_build)
    monkeypatch.setattr(
        bundle_prep,
        "verify_bundle",
        lambda bundle, expected, *, target_dir=None: {
            "bundle": str(bundle),
            "manifest_sha256": f"{expected}-manifest",
        },
    )

    report = bundle_prep.prepare_pair(output)

    clean_indexes = [
        index for index, (command, _cwd) in enumerate(commands)
        if command == ["cargo", "clean", "-p", "sw-proto"]
    ]
    old_build_index = next(
        index for index, (command, _cwd) in enumerate(commands)
        if "--version-override" in command
    )
    current_build_index = next(
        index for index, (command, _cwd) in enumerate(commands)
        if command == ["mock-current-build"]
    )
    assert len(clean_indexes) >= 2
    assert clean_indexes[0] < old_build_index < clean_indexes[1] < current_build_index

    old_command = report["old_build_command"]
    assert "--version-override" in old_command
    assert old_command[old_command.index("--version-override") + 1] == "0.4.1"
    old_source = Path(old_command[1]).parents[2]
    assert old_source.is_relative_to(target)
    assert Path(old_command[1]) == old_source / "scripts" / "rust" / "mkbundle.sh"
    assert Path(old_command[1]) != source / "scripts" / "rust" / "mkbundle.sh"
    assert report["old_build_source"]["git_revision"] == "clean-commit"
    assert report["old_build_source"]["contract_revision"] == "contract-tree"
    assert len(report["old_build_source"]["source_archive_sha256"]) == 64
    assert not any(command[:2] == ["git", "worktree"] for command, _cwd in commands)
    assert (source / "VERSION").read_text(encoding="utf-8") == "0.5.1\n"

    fail_old_build = True
    with pytest.raises(RuntimeError, match="fixture old build failed"):
        bundle_prep.prepare_pair(target / "failed-pair")
    assert (source / "VERSION").read_text(encoding="utf-8") == "0.5.1\n"
