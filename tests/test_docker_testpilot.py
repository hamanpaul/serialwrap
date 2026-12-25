"""容器假板 TestPilot 執行器與 86 支彙整契約測試（v0.5.3 A6 第二段）。

涵蓋：
- 入口腳本 ``scripts/docker/run-testpilot.sh`` 的參數、bundle 驗證、dry-run 隔離約束；
- C8 候選核對與不可繞過防線（PATH 競爭 CLI／daemon、live subject 與 manifest 比對）；
- 86 支結果彙整不變量（恰好一列、漏跑／重跑／多餘／SKIP 均不得通過、動態跟隨案例清單變更）；
- 容器／網路／暫存路徑的精確清理（無萬用字元）；
- Dockerfile 釘選基底 digest 與 testpilot-core 1.0.0 wheel SHA-256；
- 假板 115200 鮑率節流與登入狀態機行為。

同檔混合平台與資源（純 Python 邏輯為 core_portable／memory_only，bash 腳本與假 docker 為
posix_only／process_rpc），依 T14 規則不放模組層 pytestmark，逐一標在測試函式上。
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

REPO = Path(__file__).resolve().parents[1]
RUN_TESTPILOT = REPO / "scripts" / "docker" / "run-testpilot.sh"
REPORT_MOD_PATH = REPO / "scripts" / "docker" / "testpilot_report.py"
FAKE_BOARD_PATH = REPO / "scripts" / "docker" / "fake_board.py"
CONTAINER_RUNNER_PATH = REPO / "scripts" / "docker" / "run_testpilot_container.py"
RM_TOPO_RUNNER_PATH = REPO / "scripts" / "docker" / "run_rm_topo.py"
TP_DOCKERFILE = REPO / "tools" / "docker" / "testpilot.Dockerfile"
RT_DOCKERFILE = REPO / "tools" / "docker" / "remote_tunnel.Dockerfile"

PINNED_TP_WHEEL_SHA256 = "06eac66753fccbe0e22dc2b06459c0c2b444ede9253d59a077fc68bd1435233a"

RESOURCE_AUDIT_WAIVERS = {
    "interactive_desktop": "僅靜態比對 Dockerfile 套件名稱字串（含 tmux），測試本身未啟動 tmux 互動視窗",
}


def _require(path: Path) -> None:
    assert path.is_file(), f"缺少預期檔案：{path.relative_to(REPO)}"


def _load_report_mod():
    _require(REPORT_MOD_PATH)
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from scripts.docker import testpilot_report  # noqa: PLC0415

    return testpilot_report


def _load_fake_board_mod():
    _require(FAKE_BOARD_PATH)
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from scripts.docker import fake_board  # noqa: PLC0415

    return fake_board


def _make_bundle(root: Path, *, version: str = "0.5.2", impl: str = "rust") -> tuple[Path, dict[str, Any]]:
    """建立結構與 0.5.2 release bundle 一致的假候選安裝包。"""
    root.mkdir(parents=True, exist_ok=True)
    bindir = root / "bin"
    bindir.mkdir(exist_ok=True)
    cli = bindir / "serialwrap"
    daemon = bindir / "serialwrapd"
    cli.write_bytes(f"#!/bin/sh\necho serialwrap {version}\n".encode("utf-8"))
    daemon.write_bytes(f"#!/bin/sh\n# fake daemon {version}\n".encode("utf-8"))
    cli.chmod(0o755)
    daemon.chmod(0o755)
    cli_sha = hashlib.sha256(cli.read_bytes()).hexdigest()
    daemon_sha = hashlib.sha256(daemon.read_bytes()).hexdigest()
    fp = daemon_sha[:12]
    zeros40 = "0" * 40
    zeros64 = "0" * 64
    manifest: dict[str, Any] = {
        "schema_version": 1,
        "bundle_version": version,
        "stage": "rust-2",
        "target": "x86_64-unknown-linux-gnu",
        "git_revision": zeros40,
        "contract_revision": zeros40,
        "components": {
            "cli": {
                "implementation": impl,
                "version": version,
                "path": "bin/serialwrap",
                "sha256": cli_sha,
            },
            "daemon": {
                "implementation": impl,
                "version": version,
                "code_fingerprint": fp,
                "entry": ["bin/serialwrapd"],
                "launcher": {"path": "bin/serialwrapd", "sha256": daemon_sha},
                "runtime": {"path": "py/bin/python3", "python_version": "3.12.3", "sha256": zeros64},
            },
        },
        "pairing": {"rule": "exact", "cli_version": version, "daemon_version": version},
    }
    (root / "release-manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    return root, manifest


def _run_sh(*args: str, env: dict[str, str] | None = None, timeout: int = 60) -> subprocess.CompletedProcess:
    _require(RUN_TESTPILOT)
    full_env = dict(os.environ)
    if env:
        full_env.update(env)
    return subprocess.run(
        ["bash", str(RUN_TESTPILOT), *args],
        cwd=REPO,
        env=full_env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )


def _tail(cp: subprocess.CompletedProcess) -> str:
    return f"rc={cp.returncode}\n--- stdout ---\n{cp.stdout[-2000:]}\n--- stderr ---\n{cp.stderr[-2000:]}"


# ---------------------------------------------------------------- 1. Dockerfile 釘選與映像隔離


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_testpilot_dockerfile_pins_base_digest_wheel_sha_and_tools():
    """映像必須以 digest 固定基底、以 SHA-256 釘住 testpilot-core 1.0.0 wheel、裝兩 plugin 與工具，且不得預裝 serialwrap CLI。"""
    _require(TP_DOCKERFILE)
    text = TP_DOCKERFILE.read_text(encoding="utf-8")
    from_lines = [ln.strip() for ln in text.splitlines() if ln.strip().upper().startswith("FROM ")]
    assert len(from_lines) == 1, from_lines
    assert "@sha256:" in from_lines[0], f"基底映像未以 digest 固定：{from_lines[0]}"
    assert PINNED_TP_WHEEL_SHA256 in text, "Dockerfile 未釘住 testpilot-core 1.0.0 wheel 的 SHA-256"
    assert "testpilot_core-1.0.0-py3-none-any.whl" in text
    assert "sha256sum" in text
    for required in ("tmux", "minicom", "busybox", "openssl", "jq", "reliability", "regression"):
        assert required in text, f"Dockerfile 缺少必要項目：{required}"
    # 不得預先安裝 serialwrap 主套件到映像（避免 PATH 存在另一份 CLI 繞過候選核對）
    assert re.search(r"pip\s+install\b[^\n]*\s\.(?:\s|$)", text) is None, "Dockerfile 不得 pip install 主套件"
    assert "/home/" not in text, "Dockerfile 不得寫死 /home/<user>/ 路徑（R-21）"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_remote_tunnel_dockerfile_pins_base_digest_and_no_home_literal():
    """rm-topo 候選驗證用 Dockerfile 必須以 digest 固定 Ubuntu 24.04 基底且無 /home/ 字面路徑。"""
    _require(RT_DOCKERFILE)
    text = RT_DOCKERFILE.read_text(encoding="utf-8")
    from_lines = [ln.strip() for ln in text.splitlines() if ln.strip().upper().startswith("FROM ")]
    assert len(from_lines) == 1 and "@sha256:" in from_lines[0], from_lines
    for required in ("openssh-server", "openssh-client", "autossh", "iproute2", "jq", "minicom", "socat"):
        assert required in text, f"remote_tunnel.Dockerfile 缺少：{required}"
    assert "/home/" not in text, "remote_tunnel.Dockerfile 不得寫死 /home/<user>/ 路徑（R-21）"


# ---------------------------------------------------------------- 2. 入口腳本參數與隔離（dry-run）


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_testpilot_requires_bundle_and_rejects_bad_args(tmp_path: Path):
    """缺 --bundle、無效 --suite、未知旗標一律 exit 2。"""
    r_no_bundle = _run_sh("--suite", "all", "--dry-run")
    assert r_no_bundle.returncode == 2, _tail(r_no_bundle)

    bundle, _ = _make_bundle(tmp_path / "b")
    r_bad_suite = _run_sh("--bundle", str(bundle), "--suite", "invalid-suite", "--dry-run")
    assert r_bad_suite.returncode == 2, _tail(r_bad_suite)

    r_unknown_flag = _run_sh("--bundle", str(bundle), "--bogus-flag")
    assert r_unknown_flag.returncode == 2, _tail(r_unknown_flag)


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_testpilot_rejects_invalid_or_tampered_bundle_before_docker(tmp_path: Path):
    """缺檔、manifest 損毀或二進位遭竄改的 bundle 必須在碰 docker 前就 exit 2 拒跑。"""
    # 不存在的目錄
    r_missing = _run_sh("--bundle", str(tmp_path / "nope"), "--dry-run")
    assert r_missing.returncode == 2, _tail(r_missing)

    # 缺 manifest
    empty = tmp_path / "empty"
    empty.mkdir()
    r_empty = _run_sh("--bundle", str(empty), "--dry-run")
    assert r_empty.returncode == 2, _tail(r_empty)

    # 竄改 daemon 二進位（SHA-256 不符）
    tampered, _ = _make_bundle(tmp_path / "tampered")
    (tampered / "bin" / "serialwrapd").write_bytes(b"#!/bin/sh\necho evil\n")
    (tampered / "bin" / "serialwrapd").chmod(0o755)
    r_tampered = _run_sh("--bundle", str(tampered), "--dry-run")
    assert r_tampered.returncode == 2, _tail(r_tampered)
    assert "摘要" in r_tampered.stderr or "sha256" in r_tampered.stderr.lower(), _tail(r_tampered)


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_testpilot_rejects_unknown_case_and_suite_mismatch(tmp_path: Path):
    """未知 --case 或 --case 不屬於指定的 --suite 必須在啟動容器前 exit 2。"""
    bundle, _ = _make_bundle(tmp_path / "b")
    r_unknown = _run_sh("--bundle", str(bundle), "--case", "no-such-case-xyz", "--dry-run")
    assert r_unknown.returncode == 2, _tail(r_unknown)

    r_mismatch = _run_sh("--bundle", str(bundle), "--suite", "regression", "--case", "p0-doctor", "--dry-run")
    assert r_mismatch.returncode == 2, _tail(r_mismatch)

    r_mismatch2 = _run_sh("--bundle", str(bundle), "--suite", "rm-topo", "--case", "f1-limits-queryable", "--dry-run")
    assert r_mismatch2.returncode == 2, _tail(r_mismatch2)


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_testpilot_dry_run_enforces_naming_limits_and_mount_isolation(tmp_path: Path):
    """dry-run 必須符合容器隔離規則：sw-v053-tp- 名稱、--network none、--pids-limit 2000、--memory 8g、禁掛敏感路徑。"""
    bundle, _ = _make_bundle(tmp_path / "b")
    out = tmp_path / "out"
    r = _run_sh("--bundle", str(bundle), "--suite", "all", "--out", str(out), "--dry-run")
    assert r.returncode == 0, _tail(r)
    text = r.stdout
    assert "sw-v053-tp-" in text, text
    assert "--network none" in text, text
    assert "--pids-limit 2000" in text, text
    assert "--memory 8g" in text, text
    assert f"source={bundle.resolve()},target=/opt/sw-bundle,readonly" in text, text
    for forbidden in ("--privileged", "--cap-add", "docker.sock", "/run/user", ":/dev", "source=/dev"):
        assert forbidden not in text, f"dry-run 出現禁止選項或掛載：{forbidden}\n{text}"
    host_home = os.path.expanduser("~")
    # 確認不會掛載整個家目錄（tmp_path 本身位於 /tmp，非家目錄）
    assert f"source={host_home}," not in text and f"-v {host_home}:" not in text, text


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_testpilot_refuses_overwrite_existing_report(tmp_path: Path):
    """輸出目錄已有 testpilot-report.json 時拒絕覆寫（exit 2）。"""
    bundle, _ = _make_bundle(tmp_path / "b")
    out = tmp_path / "out"
    out.mkdir()
    (out / "testpilot-report.json").write_text("{}", encoding="utf-8")
    r = _run_sh("--bundle", str(bundle), "--suite", "regression", "--out", str(out), "--dry-run")
    assert r.returncode == 2, _tail(r)


# ---------------------------------------------------------------- 3. C8 候選核對與不可繞過防線


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_c8_bundle_and_live_subject_verification_fail_closed(tmp_path: Path):
    """C8：manifest／二進位篡改與 live daemon 任一身分欄位不符都必須拒跑。"""
    mod = _load_report_mod()
    bundle, manifest = _make_bundle(tmp_path / "b", version="0.5.2")
    info = mod.verify_bundle_dir(bundle)
    assert info["version"] == "0.5.2"
    assert info["implementation"] == "rust"
    assert info["code_fingerprint"] == manifest["components"]["daemon"]["code_fingerprint"]

    # 正常相符的 live subject 應通過
    good_subject = {
        "implementation": "rust",
        "version": "0.5.2",
        "code_fingerprint": manifest["components"]["daemon"]["code_fingerprint"],
        "image_sha256": manifest["components"]["daemon"]["launcher"]["sha256"],
    }
    assert mod.verify_live_subject(good_subject, bundle) == []

    # 任一欄位不符或 unknown 都必須回報拒跑理由
    for field, bad_val in (
        ("implementation", "python"),
        ("implementation", "unknown"),
        ("version", "0.5.3"),
        ("code_fingerprint", "deadbeef0000"),
        ("image_sha256", "f" * 64),
        ("image_sha256", None),
    ):
        bad = dict(good_subject, **{field: bad_val})
        errors = mod.verify_live_subject(bad, bundle)
        assert errors, f"欄位 {field}={bad_val!r} 不符卻未拒跑"


@pytest.mark.posix_only
@pytest.mark.memory_only
def test_c8_path_guard_rejects_competing_cli_on_path(tmp_path: Path):
    """防繞過（審查第 3 項）：PATH 上若出現另一份 serialwrap／serialwrapd，候選核對必須拒跑。"""
    mod = _load_report_mod()
    bundle, _ = _make_bundle(tmp_path / "bundle")
    clean_path = f"{bundle / 'bin'}:/usr/bin:/bin"
    # 僅有 bundle/bin 下的二進位 → 通過
    assert mod.check_path_only_bundle_binaries(bundle, env_path=clean_path) == []

    # 在 PATH 前面塞入另一份假 serialwrap → 必須拒跑
    decoy = tmp_path / "decoy-bin"
    decoy.mkdir()
    fake_cli = decoy / "serialwrap"
    fake_cli.write_text("#!/bin/sh\necho serialwrap 0.4.1\n", encoding="utf-8")
    fake_cli.chmod(0o755)
    polluted_front = f"{decoy}:{bundle / 'bin'}:/usr/bin:/bin"
    errors_front = mod.check_path_only_bundle_binaries(bundle, env_path=polluted_front)
    assert errors_front, "PATH 前段出現另一份 serialwrap 卻未攔截"

    # 即使塞在 PATH 後段（可能被其他腳本誤叫到）也必須攔截
    polluted_back = f"{bundle / 'bin'}:{decoy}:/usr/bin:/bin"
    errors_back = mod.check_path_only_bundle_binaries(bundle, env_path=polluted_back)
    assert errors_back, "PATH 後段出現另一份 serialwrap 卻未攔截"


# ---------------------------------------------------------------- 4. 86 支逐支彙整契約（審查第 2 項）


def _all_entries(mod) -> list[dict[str, Any]]:
    return mod.discover_case_catalog()


def _make_full_pass_observations(catalog: list[dict[str, Any]], unsupported_ids: set[str]) -> list[dict[str, Any]]:
    rows = []
    for item in catalog:
        cid = item["id"]
        if cid in unsupported_ids:
            rows.append({
                "id": cid,
                "status": "ENV_UNSUPPORTED",
                "reason_code": "env_unsupported:container_no_real_reboot",
                "reason": "環境不支援：容器內無真實板卡重開／硬體能力",
                "duration_s": 0.0,
            })
        else:
            rows.append({
                "id": cid,
                "status": "PASS",
                "reason_code": "",
                "reason": "",
                "duration_s": 1.2,
            })
    return rows


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_aggregator_discovers_86_cases_and_renders_exact_one_row_each(tmp_path: Path):
    """預設動態盤點 86 支（49 regression + 37 realhw）；全數為 PASS 或附理由 ENV_UNSUPPORTED 時才 overall=PASS。"""
    mod = _load_report_mod()
    catalog = _all_entries(mod)
    assert len(catalog) == 86
    assert len({c["id"] for c in catalog}) == 86
    assert sum(1 for c in catalog if c["plugin"] == "serialwrap_regression") == 49
    assert sum(1 for c in catalog if c["plugin"] == "serialwrap_reliability") == 37

    unsupported = {"f4-usb-fast-reattach", "p1-hp-cycle"}
    obs = _make_full_pass_observations(catalog, unsupported)
    subject = {"implementation": "rust", "version": "0.5.2", "code_fingerprint": "aec89de8f976", "image_sha256": "a" * 64}
    report = mod.aggregate_results(
        catalog=catalog,
        observations=obs,
        suite="all",
        requested_cases=None,
        subject=subject,
        candidate={"version": "0.5.2", "implementation": "rust", "code_fingerprint": "aec89de8f976"},
        elapsed_s=12.3,
    )
    assert report["overall"] == "PASS"
    assert report["integrity_errors"] == []
    assert len(report["cases"]) == 86
    assert len({r["id"] for r in report["cases"]}) == 86
    assert report["summary"] == {
        "total": 86,
        "passed": 84,
        "failed": 0,
        "skipped": 0,
        "env_unsupported": 2,
        "missing": 0,
        "duplicate": 0,
        "unexpected": 0,
    }
    md = mod.render_markdown(report)
    assert "aec89de8f976" in md
    assert "0.5.2" in md
    for item in catalog:
        assert f"| `{item['id']}` |" in md


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("mutation", ["missing", "duplicate", "unexpected", "runtime_skip", "empty_unsupported_reason", "zero_passed"])
def test_aggregator_fails_closed_on_missing_duplicate_skip_or_invalid_rows(mutation: str):
    """審查第 2 項：漏跑、重跑重複、未知案例、執行中 SKIP、無理由環境不支援、0 PASS 都不得顯示全部通過。"""
    mod = _load_report_mod()
    catalog = _all_entries(mod)
    obs = _make_full_pass_observations(catalog, {"f4-usb-fast-reattach"})

    if mutation == "missing":
        obs = [r for r in obs if r["id"] != "p0-doctor"]
    elif mutation == "duplicate":
        obs.append({"id": "p0-doctor", "status": "PASS", "reason_code": "", "reason": "", "duration_s": 0.5})
    elif mutation == "unexpected":
        obs.append({"id": "ghost-case-999", "status": "PASS", "reason_code": "", "reason": "", "duration_s": 0.1})
    elif mutation == "runtime_skip":
        for row in obs:
            if row["id"] == "f7-larger-file-not-truncated":
                row["status"] = "SKIP"
                row["reason_code"] = "transfer_env_all_boards"
                row["reason"] = "執行中 SKIP"
    elif mutation == "empty_unsupported_reason":
        for row in obs:
            if row["id"] == "f4-usb-fast-reattach":
                row["reason"] = "   "
    elif mutation == "zero_passed":
        obs = _make_full_pass_observations(catalog, {c["id"] for c in catalog})

    report = mod.aggregate_results(
        catalog=catalog,
        observations=obs,
        suite="all",
        requested_cases=None,
        subject={"implementation": "rust", "version": "0.5.2", "code_fingerprint": "aec89de8f976", "image_sha256": "a" * 64},
        candidate={"version": "0.5.2", "implementation": "rust", "code_fingerprint": "aec89de8f976"},
        elapsed_s=5.0,
    )
    assert report["overall"] == "FAIL", f"突變 {mutation} 竟然判 PASS：{report['summary']}"
    if mutation == "runtime_skip":
        assert report["summary"]["skipped"] == 1
        row = next(r for r in report["cases"] if r["id"] == "f7-larger-file-not-truncated")
        assert row["status"] == "SKIP", "執行中 SKIP 不得被改寫成 ENV_UNSUPPORTED"
    elif mutation == "missing":
        assert report["summary"]["missing"] == 1
        assert any("p0-doctor" in err for err in report["integrity_errors"])
    elif mutation == "duplicate":
        assert report["summary"]["duplicate"] == 1
        assert any("p0-doctor" in err for err in report["integrity_errors"])
    elif mutation == "unexpected":
        assert report["summary"]["unexpected"] == 1
        assert any("ghost-case-999" in err for err in report["integrity_errors"])


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_aggregator_tracks_dynamic_registry_changes(monkeypatch: pytest.MonkeyPatch):
    """審查第 2 項：案例清單改變時（新增或移除案例），彙整必須跟著變、不得寫死 86 支。"""
    mod = _load_report_mod()
    base_catalog = _all_entries(mod)
    base_obs = _make_full_pass_observations(base_catalog, set())

    # 1) 模擬 registry 新增第 87 支案例：舊的 86 支結果送進去必須因漏跑第 87 支而 FAIL
    from serialwrap_regression import core as reg_core  # noqa: PLC0415

    orig_reg = reg_core.load_registry()
    extra_case = SimpleNamespace(
        id="f99-synthetic-added-case",
        family="F12",
        title="synthetic",
        destructive=False,
        requires=(),
    )
    monkeypatch.setattr(reg_core, "load_registry", lambda: [*orig_reg, extra_case])
    grown_catalog = mod.discover_case_catalog()
    assert len(grown_catalog) == len(base_catalog) + 1
    rep_grown = mod.aggregate_results(
        catalog=grown_catalog,
        observations=base_obs,
        suite="all",
        requested_cases=None,
        subject={"implementation": "rust", "version": "0.5.2", "code_fingerprint": "aec89de8f976", "image_sha256": "a" * 64},
        candidate={"version": "0.5.2", "implementation": "rust", "code_fingerprint": "aec89de8f976"},
        elapsed_s=1.0,
    )
    assert rep_grown["overall"] == "FAIL"
    assert rep_grown["summary"]["total"] == len(base_catalog) + 1
    assert rep_grown["summary"]["missing"] == 1

    # 2) 模擬 registry 移除 1 支案例：舊的 86 支結果送進去必須因多出未知案例而 FAIL
    monkeypatch.setattr(reg_core, "load_registry", lambda: list(orig_reg[:-1]))
    shrunk_catalog = mod.discover_case_catalog()
    assert len(shrunk_catalog) == len(base_catalog) - 1
    rep_shrunk = mod.aggregate_results(
        catalog=shrunk_catalog,
        observations=base_obs,
        suite="all",
        requested_cases=None,
        subject={"implementation": "rust", "version": "0.5.2", "code_fingerprint": "aec89de8f976", "image_sha256": "a" * 64},
        candidate={"version": "0.5.2", "implementation": "rust", "code_fingerprint": "aec89de8f976"},
        elapsed_s=1.0,
    )
    assert rep_shrunk["overall"] == "FAIL"
    assert rep_shrunk["summary"]["total"] == len(base_catalog) - 1
    assert rep_shrunk["summary"]["unexpected"] == 1


# ---------------------------------------------------------------- 5. 容器殘留清理與無萬用字元刪除


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_run_testpilot_cleans_exact_container_and_temp_on_failure(tmp_path: Path):
    """容器失敗離開時，必須只依確切全名清理自己建立的容器並清掉暫存工作目錄，不得動其他容器。"""
    bundle, _ = _make_bundle(tmp_path / "bundle")
    out = tmp_path / "out"
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    docker_log = tmp_path / "docker.log"
    fake_docker = fake_bin / "docker"
    fake_docker.write_text(
        f"""#!/bin/sh
printf '%s\\n' "$*" >> "{docker_log}"
case "$1" in
  info) exit 0 ;;
  build) exit 0 ;;
  run) exit 1 ;;
  rm|stop|network|image) exit 0 ;;
esac
exit 0
""",
        encoding="utf-8",
    )
    fake_docker.chmod(0o755)
    env = {"PATH": f"{fake_bin}:{os.environ.get('PATH', '')}"}
    r = _run_sh("--bundle", str(bundle), "--suite", "regression", "--case", "f1-limits-queryable", "--out", str(out), env=env)
    assert r.returncode != 0, _tail(r)
    lines = docker_log.read_text(encoding="utf-8").splitlines()
    run_lines = [ln for ln in lines if ln.startswith("run ")]
    assert len(run_lines) == 1, lines
    m = re.search(r"--name\s+(sw-v053-tp-\S+)", run_lines[0])
    assert m is not None, run_lines[0]
    container_name = m.group(1)
    # 必須以確切容器名執行 rm -f（不使用 filter 或萬用字元）
    assert any(ln == f"rm -f {container_name}" for ln in lines), lines
    assert not any("thala" in ln or "*" in ln for ln in lines), lines


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_scripts_use_no_wildcard_rm():
    """安全提醒：清理腳本不得用任何萬用字元執行刪除。"""
    for path in (RUN_TESTPILOT, RM_TOPO_RUNNER_PATH, CONTAINER_RUNNER_PATH):
        _require(path)
        text = path.read_text(encoding="utf-8")
        assert re.search(r"\brm\s+-[^\n]*\*", text) is None, f"{path.name} 含萬用字元 rm"


# ---------------------------------------------------------------- 6. 假板鮑率節流與登入狀態機


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_fake_board_baud_pacer_115200_rate():
    """假板 115200 鮑率節流（10 bits/byte = 11520 B/s）：小突發無延遲、持續流量精準限速。"""
    fb = _load_fake_board_mod()
    now = [0.0]
    slept: list[float] = []

    def fake_sleep(dt: float) -> None:
        slept.append(dt)
        now[0] += dt

    pacer = fb.BaudPacer(baud=115200, burst_bytes=64, clock=lambda: now[0], sleeper=fake_sleep)
    # 32 bytes 在 burst 內 → 零睡眠
    pacer.pace(32)
    assert slept == []
    # 再送 11520 bytes → 應推進約 1.0 秒（允許扣掉剩餘 32B burst）
    for _ in range(90):
        pacer.pace(128)
    assert 0.95 <= now[0] <= 1.05, f"11520B @ 115200 baud 應接近 1.0s，實得 {now[0]:.4f}s"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_fake_board_login_gate_rejects_bad_creds_and_enters_bdk_then_shell():
    """登入型假板狀態機：錯誤帳密回 Login incorrect、正確帳密進帶前導空白 BDK prompt，收 sh 才進 shell。"""
    fb = _load_fake_board_mod()
    gate = fb.LoginGate(username="brcmuser", password="secret99", hostname="brcm")
    out0 = gate.feed(b"\r")
    assert b"login: " in out0
    out1 = gate.feed(b"brcmuser\r")
    assert b"Password: " in out1
    # 錯誤密碼不得回顯密碼原文且回 Login incorrect
    out_bad = gate.feed(b"wrongpass\r")
    assert b"wrongpass" not in out_bad
    assert b"Login incorrect" in out_bad
    assert b"login: " in out_bad
    # 正確帳密進 BDK prompt（前導空白 ` > `）
    gate.feed(b"brcmuser\r")
    out_ok = gate.feed(b"secret99\r")
    assert b"secret99" not in out_ok
    assert b" > " in out_ok
    assert gate.state == "bdk"
    # 送 sh 才切換到 shell 狀態
    _ = gate.feed(b"sh\r")
    assert gate.state == "shell"
