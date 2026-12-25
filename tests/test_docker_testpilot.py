"""容器假板 TestPilot 執行器與逐支彙整契約測試（v0.5.3 A6 第二段）。

涵蓋：
- 入口腳本 ``scripts/docker/run-testpilot.sh`` 的參數、bundle 驗證、dry-run 隔離約束；
- C8 候選核對與不可繞過防線（PATH 競爭 CLI／daemon、live subject 與 manifest 比對）；
- 逐支結果彙整不變量（恰好一列、漏跑／重跑／多餘／SKIP 均不得通過、動態跟隨案例清單變更）；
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
import shlex
import shutil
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
FAKE_BOARD_CORE_PATH = REPO / "scripts" / "docker" / "fake_board_core.py"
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


def _load_fake_board_core_mod():
    _require(FAKE_BOARD_CORE_PATH)
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from scripts.docker import fake_board_core  # noqa: PLC0415

    return fake_board_core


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
            # 候選必須宣告 profiles 摘要（V053-87074e6-1）；需要真實樹摘要的測試自行覆寫。
            "assets": {"profiles_sha256": "a" * 64},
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


# ---------------------------------------------------------------- 4. 逐支彙整契約（審查第 2 項）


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
def test_container_unsupported_list_only_names_known_cases_and_covers_boot_family():
    """需要實體設備的清單只能列現有案例；開機類（F9）除了不重開板子的一支以外都需要實板，新增案例時不得漏列而在容器內被當成失敗。"""
    mod = _load_report_mod()
    ids = {c["id"] for c in _all_entries(mod)}
    listed = set(mod.CONTAINER_UNSUPPORTED_REASONS)
    assert listed <= ids, sorted(listed - ids)
    runs_without_reboot = {"f9-prpl-timeout-ctrl-c-no-logout"}
    assert runs_without_reboot <= ids and not runs_without_reboot & listed
    boot = {i for i in ids if i.startswith("f9-")} - runs_without_reboot
    assert boot <= listed, sorted(boot - listed)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_aggregator_discovers_every_case_and_renders_exact_one_row_each(tmp_path: Path):
    """預設動態盤點 88 支（51 regression + 37 realhw）；全數為 PASS 或附理由 ENV_UNSUPPORTED 時才 overall=PASS。"""
    mod = _load_report_mod()
    catalog = _all_entries(mod)
    assert len(catalog) == 88
    assert len({c["id"] for c in catalog}) == 88
    assert sum(1 for c in catalog if c["plugin"] == "serialwrap_regression") == 51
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
    assert len(report["cases"]) == 88
    assert len({r["id"] for r in report["cases"]}) == 88
    assert report["summary"] == {
        "total": 88,
        "passed": 86,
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
    """審查第 2 項：案例清單改變時（新增或移除案例），彙整必須跟著變、不得寫死數量。"""
    mod = _load_report_mod()
    base_catalog = _all_entries(mod)
    base_obs = _make_full_pass_observations(base_catalog, set())

    # 1) 模擬 registry 新增一支案例：舊的結果送進去必須因漏跑新案例而 FAIL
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

    # 2) 模擬 registry 移除 1 支案例：舊的結果送進去必須因多出未知案例而 FAIL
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
    tmpdir = tmp_path / "tmpdir"
    tmpdir.mkdir()
    env = {"PATH": f"{fake_bin}:{os.environ.get('PATH', '')}", "TMPDIR": str(tmpdir)}
    r = _run_sh("--bundle", str(bundle), "--suite", "regression", "--case", "f1-limits-queryable", "--out", str(out), env=env)
    assert r.returncode != 0, _tail(r)
    lines = docker_log.read_text(encoding="utf-8").splitlines()
    run_lines = [ln for ln in lines if ln.startswith("run ")]
    assert len(run_lines) == 1, lines
    m = re.search(r"--name\s+(sw-v053-tp-\S+)", run_lines[0])
    assert m is not None, run_lines[0]
    container_name = m.group(1)
    # 必須以確切容器名執行 rm -f（不使用 name= 子字串 filter 或萬用字元）
    assert any(ln == f"rm -f {container_name}" for ln in lines), lines
    assert not any("--filter name=" in ln for ln in lines), lines
    assert not any("thala" in ln or "*" in ln for ln in lines), lines
    # 暫存工作目錄必須已清除（V053-767220f-11）
    leftover_works = list((tmp_path / "tmpdir").glob("sw-v053-tp-work.*"))
    assert leftover_works == [], leftover_works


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
    fb = _load_fake_board_core_mod()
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
    fb = _load_fake_board_core_mod()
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


# ---------------------------------------------------------------- 7. 審查回合回歸測試（V053-767220f-1～11）


_DOCKER_NAME_RE = re.compile(r"^[a-z0-9]+([._-][a-z0-9]+)*$")


def _load_container_runner_mod():
    _require(CONTAINER_RUNNER_PATH)
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from scripts.docker import run_testpilot_container  # noqa: PLC0415

    return run_testpilot_container


def _load_rm_topo_mod():
    _require(RM_TOPO_RUNNER_PATH)
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from scripts.docker import run_rm_topo  # noqa: PLC0415

    return run_rm_topo


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_767220f_1_dry_run_names_tags_lowercase_and_shard_flags(tmp_path: Path):
    """V053-767220f-1：dry-run 印出的每個 -t／--name／前綴都必須全小寫合規，且容器具備 --init／--label／--shard／--run-id。"""
    bundle, _ = _make_bundle(tmp_path / "b")
    out = tmp_path / "out"
    r = _run_sh("--bundle", str(bundle), "--suite", "all", "--out", str(out), "--dry-run")
    assert r.returncode == 0, _tail(r)

    cmd_lines = [ln[2:] for ln in r.stdout.splitlines() if ln.startswith("+ ")]
    assert cmd_lines, r.stdout
    checked_names: list[str] = []
    docker_run_lines: list[list[str]] = []
    for raw in cmd_lines:
        tokens = shlex.split(raw)
        if tokens[:2] == ["docker", "run"]:
            docker_run_lines.append(tokens)
        for i, tok in enumerate(tokens[:-1]):
            if tok in ("-t", "--name", "--image-tag", "--container-prefix", "--network-prefix"):
                val = tokens[i + 1]
                checked_names.append(val)
                assert val.startswith("sw-v053-tp-"), f"名稱未帶 sw-v053-tp- 前綴：{val}"
                assert _DOCKER_NAME_RE.fullmatch(val), f"不合法或含大寫的 Docker 名稱／tag：{val}"
                if tok == "--container-prefix":
                    # Docker 內嵌 DNS 標籤上限 63 字元：前綴＋最長角色（-attackerap-）＋rhw<8位pid>-<16碼tag>
                    max_hostname_len = len(val) + len("-attackerap-rhw99999999-") + 16
                    assert max_hostname_len <= 63, (
                        f"rm-topo 容器主機名可能超過 63 字元 DNS 上限（{max_hostname_len}）：{val}"
                    )
    assert len(checked_names) >= 5, checked_names
    assert len(docker_run_lines) >= 2, f"全量套件應切分多個容器分片：{docker_run_lines}"
    for tokens in docker_run_lines:
        assert "--init" in tokens, tokens
        assert "--shard" in tokens, tokens
        assert "--run-id" in tokens, tokens
        assert any(
            tokens[i] == "--label" and tokens[i + 1].startswith("sw.v053.tp.run_id=")
            for i in range(len(tokens) - 1)
        ), tokens


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_767220f_1_build_failure_still_writes_fail_report(tmp_path: Path):
    """V053-767220f-1：假 docker build 拒絕不合法 tag 且建置失敗時，入口必須仍產出 overall=FAIL 的報告。"""
    bundle, _ = _make_bundle(tmp_path / "bundle")
    out = tmp_path / "out"
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    fake_docker = fake_bin / "docker"
    fake_docker.write_text(
        """#!/usr/bin/env python3
import re, sys
args = sys.argv[1:]
if not args:
    sys.exit(0)
cmd = args[0]
if cmd == "info":
    sys.exit(0)
if cmd == "build":
    for i, a in enumerate(args[:-1]):
        if a == "-t":
            tag = args[i + 1]
            if not re.fullmatch(r"[a-z0-9]+([._-][a-z0-9]+)*", tag):
                sys.stderr.write(f"ERROR: invalid tag {tag!r}: repository name must be lowercase\\n")
                sys.exit(1)
    sys.stderr.write("simulated build failure\\n")
    sys.exit(1)
sys.exit(0)
""",
        encoding="utf-8",
    )
    fake_docker.chmod(0o755)
    tmpdir = tmp_path / "tmpdir"
    tmpdir.mkdir()
    env = {"PATH": f"{fake_bin}:{os.environ.get('PATH', '')}", "TMPDIR": str(tmpdir)}
    r = _run_sh(
        "--bundle", str(bundle), "--suite", "regression", "--case", "f1-limits-queryable",
        "--out", str(out), env=env,
    )
    assert r.returncode != 0, _tail(r)
    assert "repository name must be lowercase" not in r.stderr, _tail(r)
    rep_json = out / "testpilot-report.json"
    rep_md = out / "testpilot-report.md"
    assert rep_json.is_file(), f"docker build 失敗時未產出 JSON 報告：{_tail(r)}"
    assert rep_md.is_file(), f"docker build 失敗時未產出 Markdown 報告：{_tail(r)}"
    doc = json.loads(rep_json.read_text(encoding="utf-8"))
    assert doc["overall"] == "FAIL", doc
    assert any(st.get("name") == "build-testpilot" and st.get("rc") != 0 for st in doc.get("steps") or []), doc
    assert doc.get("integrity_errors"), doc


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_767220f_2_dockerfile_chowns_swtest_home_recursively():
    """V053-767220f-2：Dockerfile 必須建齊 .local/share 並遞迴 chown /var/lib/swtest，不留 root 擁有的 .local。"""
    text = TP_DOCKERFILE.read_text(encoding="utf-8")
    assert "/var/lib/swtest/.local/share" in text, "Dockerfile 缺少 /var/lib/swtest/.local/share"
    assert "chown -R swtest:swtest /var/lib/swtest" in text, "Dockerfile 必須遞迴 chown -R swtest:swtest /var/lib/swtest"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_767220f_2_container_runner_writes_sub_report_on_early_env_error(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """V053-767220f-2：_build_env 等早段初始化拋例外時，容器執行器仍須寫出帶 run_id 與 runner_errors 的子報告。"""
    runner = _load_container_runner_mod()
    out_dir = tmp_path / "out"
    run_root = tmp_path / "run-root"
    monkeypatch.setattr(runner, "OUT_DIR", out_dir)
    monkeypatch.setattr(runner, "RUN_ROOT", run_root)

    def boom(_work: Path, **_kw: Any) -> dict[str, str]:
        raise PermissionError(13, "Permission denied", "/var/lib/swtest/.local/share")

    monkeypatch.setattr(runner, "_build_env", boom)
    rc = runner.main(["--suite", "regression", "--shard", "regression", "--run-id", "run-early-err"])
    assert rc != 0
    sub_path = out_dir / "container-results-regression.json"
    assert sub_path.is_file(), "早段初始化失敗時未寫出子報告"
    doc = json.loads(sub_path.read_text(encoding="utf-8"))
    assert doc.get("run_id") == "run-early-err", doc
    assert any("PermissionError" in err for err in doc.get("runner_errors") or []), doc


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize(
    "stale_file",
    [
        "container-results.json",
        "container-results-regression.json",
        "container-results-realhw.json",
        "rm-topo-results.json",
        "testpilot-report.md",
    ],
)
def test_v053_767220f_3_refuses_stale_sub_reports_in_out_dir(tmp_path: Path, stale_file: str):
    """V053-767220f-3：輸出目錄殘留任何舊子報告或舊報表時，入口必須在碰 docker 前直接拒跑（exit 2）。"""
    bundle, _ = _make_bundle(tmp_path / "b")
    out = tmp_path / "out"
    out.mkdir()
    (out / stale_file).write_text('{"observations": []}\n', encoding="utf-8")
    r = _run_sh("--bundle", str(bundle), "--suite", "regression", "--case", "f1-limits-queryable", "--out", str(out), "--dry-run")
    assert r.returncode == 2, _tail(r)


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_767220f_3_aggregator_rejects_stale_run_id_and_nonzero_step(tmp_path: Path):
    """V053-767220f-3：run_id 不符或缺少的子報告一律不採用；任一子步驟結束碼非 0 一律判 FAIL。"""
    mod = _load_report_mod()
    bundle, manifest = _make_bundle(tmp_path / "b", version="0.5.2")
    good_subject = {
        "implementation": "rust",
        "version": "0.5.2",
        "code_fingerprint": manifest["components"]["daemon"]["code_fingerprint"],
        "image_sha256": manifest["components"]["daemon"]["launcher"]["sha256"],
    }
    stale_sub = tmp_path / "container-results-regression.json"
    stale_sub.write_text(
        json.dumps(
            {
                "run_id": "stale-run-000",
                "shard": "regression",
                "subject": good_subject,
                "candidate_errors": [],
                "runner_errors": [],
                "observations": [
                    {"id": "f1-limits-queryable", "status": "PASS", "reason_code": "", "reason": "", "duration_s": 0.5}
                ],
            }
        ),
        encoding="utf-8",
    )
    out_stale = tmp_path / "out-stale"
    rc_stale = mod.main([
        "aggregate",
        "--bundle", str(bundle),
        "--suite", "regression",
        "--case", "f1-limits-queryable",
        "--input", str(stale_sub),
        "--out", str(out_stale),
        "--run-id", "fresh-run-111",
        "--step", "container-regression=0",
    ])
    assert rc_stale == 1
    rep_stale = json.loads((out_stale / "testpilot-report.json").read_text(encoding="utf-8"))
    assert rep_stale["overall"] == "FAIL"
    assert rep_stale["summary"]["passed"] == 0
    assert rep_stale["summary"]["missing"] == 1
    assert any("run_id" in e for e in rep_stale["integrity_errors"]), rep_stale["integrity_errors"]

    # run_id 相符且全部 PASS，但子步驟 rc=1 → 仍必須 FAIL
    fresh_sub = tmp_path / "container-results-fresh.json"
    fresh_sub.write_text(
        json.dumps(
            {
                "run_id": "fresh-run-222",
                "shard": "regression",
                "subject": good_subject,
                "candidate_errors": [],
                "runner_errors": [],
                "observations": [
                    {"id": "f1-limits-queryable", "status": "PASS", "reason_code": "", "reason": "", "duration_s": 0.5}
                ],
            }
        ),
        encoding="utf-8",
    )
    out_step = tmp_path / "out-step"
    rc_step = mod.main([
        "aggregate",
        "--bundle", str(bundle),
        "--suite", "regression",
        "--case", "f1-limits-queryable",
        "--input", str(fresh_sub),
        "--out", str(out_step),
        "--run-id", "fresh-run-222",
        "--step", "container-regression=1",
    ])
    assert rc_step == 1
    rep_step = json.loads((out_step / "testpilot-report.json").read_text(encoding="utf-8"))
    assert rep_step["overall"] == "FAIL"
    assert any("container-regression" in e for e in rep_step["integrity_errors"]), rep_step["integrity_errors"]
    # 報告必須寫明受測 commit 與 bundle 雜湊
    md_step = (out_step / "testpilot-report.md").read_text(encoding="utf-8")
    assert manifest["components"]["cli"]["sha256"][:16] in md_step
    assert manifest["components"]["daemon"]["launcher"]["sha256"][:16] in md_step
    assert rep_step.get("repo_commit"), rep_step


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_767220f_3_all_skipped_cases_never_pass_end_to_end(tmp_path: Path):
    """審查第 2 項：全部案例略過（SKIP）時，即使 docker 回 0 也絕對不得得到 PASS。"""
    bundle, manifest = _make_bundle(tmp_path / "bundle", version="0.5.2")
    out = tmp_path / "out"
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    fp = manifest["components"]["daemon"]["code_fingerprint"]
    daemon_sha = manifest["components"]["daemon"]["launcher"]["sha256"]
    fake_docker = fake_bin / "docker"
    fake_docker.write_text(
        f"""#!/usr/bin/env python3
import json, pathlib, sys
args = sys.argv[1:]
if not args or args[0] in ("info", "build", "rm", "image", "ps", "network"):
    sys.exit(0)
if args[0] == "run":
    out_dir = None
    run_id = ""
    shard = ""
    for i, a in enumerate(args):
        if a == "--mount" and "target=/out" in args[i + 1]:
            for part in args[i + 1].split(","):
                if part.startswith("source="):
                    out_dir = pathlib.Path(part.split("=", 1)[1])
        elif a == "--run-id":
            run_id = args[i + 1]
        elif a == "--shard":
            shard = args[i + 1]
    assert out_dir is not None and run_id and shard
    (out_dir / f"container-results-{{shard}}.json").write_text(
        json.dumps({{
            "run_id": run_id,
            "shard": shard,
            "subject": {{
                "implementation": "rust",
                "version": "0.5.2",
                "code_fingerprint": {fp!r},
                "image_sha256": {daemon_sha!r},
            }},
            "candidate_errors": [],
            "runner_errors": [],
            "observations": [
                {{"id": "f1-limits-queryable", "status": "SKIP", "category": "environment", "reason_code": "simulated_skip", "reason": "略過測試", "duration_s": 0.1}}
            ],
        }}),
        encoding="utf-8",
    )
    sys.exit(0)
sys.exit(0)
""",
        encoding="utf-8",
    )
    fake_docker.chmod(0o755)
    tmpdir = tmp_path / "tmpdir"
    tmpdir.mkdir()
    env = {"PATH": f"{fake_bin}:{os.environ.get('PATH', '')}", "TMPDIR": str(tmpdir)}
    r = _run_sh(
        "--bundle", str(bundle), "--suite", "regression", "--case", "f1-limits-queryable",
        "--out", str(out), env=env,
    )
    assert r.returncode != 0, _tail(r)
    doc = json.loads((out / "testpilot-report.json").read_text(encoding="utf-8"))
    assert doc["overall"] == "FAIL", doc
    assert doc["summary"]["skipped"] == 1
    assert doc["summary"]["passed"] == 0


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_767220f_5_run_rm_topo_sets_unique_resource_tag_and_label(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """V053-767220f-5：run_rm_topo 必須設定 16 位十六進位 SW_STAGE3_RESOURCE_TAG 與 DOCKER_LABEL，不退回 rhw<pid> 子字串清掃。"""
    rm_mod = _load_rm_topo_mod()
    bundle, manifest = _make_bundle(tmp_path / "b", version="0.5.2")
    out = tmp_path / "out"
    seen_env: dict[str, str | None] = {}

    def fake_topo(ctx, topo: str):
        seen_env["tag"] = os.environ.get("SW_STAGE3_RESOURCE_TAG")
        seen_env["label"] = os.environ.get("DOCKER_LABEL")
        # 寫入模擬的實測候選核對 JSON 行
        measured = {
            "implementation": "rust",
            "version": "0.5.2",
            "code_fingerprint": manifest["components"]["daemon"]["code_fingerprint"],
            "image_sha256": manifest["components"]["daemon"]["launcher"]["sha256"],
        }
        ctx.note(f"{topo}.log", f"[serialwrap]   候選核對量測：{json.dumps(measured, sort_keys=True)}\n")
        return rm_mod.harness.CaseResult("PASS", reason="ok")

    monkeypatch.setattr(rm_mod.remote, "_run_candidate_topology", fake_topo)
    # 封鎖真實 docker 呼叫（收尾 label 清理）
    label_calls: list[list[str]] = []

    def fake_subproc_run(argv, *args, **kwargs):
        label_calls.append([str(a) for a in argv])
        return subprocess.CompletedProcess(argv, 0, stdout="", stderr="")

    monkeypatch.setattr(rm_mod.subprocess, "run", fake_subproc_run)

    rc = rm_mod.main([
        "--bundle", str(bundle),
        "--out", str(out),
        "--image-tag", "sw-v053-tp-test-rt-img",
        "--container-prefix", "sw-v053-tp-test-rt",
        "--network-prefix", "sw-v053-tp-test-net",
        "--case", "rm-topo-direct",
        "--run-id", "run-rm-55",
    ])
    assert rc == 0
    assert seen_env["tag"] and re.fullmatch(r"[0-9a-f]{16}", seen_env["tag"]), seen_env
    assert seen_env["label"] == "sw.v053.tp.run_id=run-rm-55", seen_env
    # label 清理不得使用 --filter name=
    assert all("--filter" not in cmd or any(a.startswith("label=sw.v053.tp.run_id=run-rm-55") for a in cmd) for cmd in label_calls), label_calls
    sub = json.loads((out / "rm-topo-results.json").read_text(encoding="utf-8"))
    assert sub["run_id"] == "run-rm-55"
    assert sub["subject"]["code_fingerprint"] == manifest["components"]["daemon"]["code_fingerprint"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_767220f_8_run_rm_topo_does_not_copy_manifest_subject_when_unmeasured(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """V053-767220f-8：rm-topo 失敗或未印出實際量測身分時，不得從 manifest 抄寫 subject 假裝已量測。"""
    rm_mod = _load_rm_topo_mod()
    bundle, _ = _make_bundle(tmp_path / "b", version="0.5.2")
    out = tmp_path / "out"

    def fake_fail_topo(ctx, topo: str):
        ctx.note(f"{topo}.log", "[serialwrap] FAIL: cmd stdout mismatch\n")
        return rm_mod.harness.CaseResult("FAIL", reason="stdout mismatch", category="test", reason_code="topo_fail")

    monkeypatch.setattr(rm_mod.remote, "_run_candidate_topology", fake_fail_topo)
    monkeypatch.setattr(
        rm_mod.subprocess,
        "run",
        lambda argv, *a, **k: subprocess.CompletedProcess(argv, 0, stdout="", stderr=""),
    )
    rc = rm_mod.main([
        "--bundle", str(bundle),
        "--out", str(out),
        "--image-tag", "sw-v053-tp-test-rt-img",
        "--container-prefix", "sw-v053-tp-test-rt",
        "--network-prefix", "sw-v053-tp-test-net",
        "--case", "rm-topo-direct",
        "--run-id", "run-rm-fail",
    ])
    assert rc == 0
    sub = json.loads((out / "rm-topo-results.json").read_text(encoding="utf-8"))
    assert sub["subject"] == {}, f"未量測到 live daemon 卻從 manifest 抄寫了 subject：{sub['subject']}"


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_767220f_5_label_cleanup_preserves_bystander_containers_and_networks(tmp_path: Path):
    """審查第 3 項：同時存在其他專案／同前綴容器與網路時，清理只刪自己帶標籤的資源，別人完全不受影響。"""
    bundle, _ = _make_bundle(tmp_path / "bundle")
    out = tmp_path / "out"
    state_file = tmp_path / "docker-state.json"
    bystander_containers = {
        "thala-runtime": {"label": "other=1"},
        "sw-v053-tp-other-box": {"label": "sw.v053.tp.run_id=other-run"},
        "sw-rt-uart1-rhw1234": {"label": ""},
    }
    bystander_networks = {
        "net_agent_pull_586234": {"label": ""},
        "net_gw_3426812": {"label": ""},
        "sw-v053-tp-other-net": {"label": "sw.v053.tp.run_id=other-run"},
    }
    state_file.write_text(
        json.dumps({"containers": bystander_containers, "networks": bystander_networks, "calls": []}),
        encoding="utf-8",
    )
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    fake_docker = fake_bin / "docker"
    fake_docker.write_text(
        f"""#!/usr/bin/env python3
import json, pathlib, sys
sf = pathlib.Path({str(state_file)!r})
st = json.loads(sf.read_text(encoding="utf-8"))
args = sys.argv[1:]
st["calls"].append(args)
rc = 0
if args[:1] == ["info"] or args[:1] == ["build"]:
    pass
elif args[:1] == ["run"]:
    name = ""
    label = ""
    for i, a in enumerate(args[:-1]):
        if a == "--name": name = args[i + 1]
        elif a == "--label": label = args[i + 1]
    if name:
        st["containers"][name] = {{"label": label}}
    if label:
        # 同時模擬本輪產生的附帶容器與網路（不在 CREATED_CONTAINERS 名單內），驗證標籤清掃會一併清掉。
        st["containers"]["sw-v053-tp-child-aux"] = {{"label": label}}
        st["networks"]["sw-v053-tp-child-net"] = {{"label": label}}
    rc = 1  # 模擬容器異常退出，觸發清理
elif args[:2] == ["ps", "-aq"]:
    flt = args[-1] if "--filter" in args else ""
    if flt.startswith("label="):
        want = flt.split("=", 1)[1]
        for k, v in st["containers"].items():
            if v.get("label") == want:
                print(k)
    elif flt.startswith("name="):
        sys.stderr.write("FORBIDDEN_SUBSTRING_FILTER\\n")
        rc = 99
elif args[:2] == ["rm", "-f"]:
    for name in args[2:]:
        st["containers"].pop(name, None)
elif args[:3] == ["network", "ls", "-q"]:
    flt = args[-1] if "--filter" in args else ""
    if flt.startswith("label="):
        want = flt.split("=", 1)[1]
        for k, v in st["networks"].items():
            if v.get("label") == want:
                print(k)
    elif flt.startswith("name="):
        sys.stderr.write("FORBIDDEN_SUBSTRING_FILTER\\n")
        rc = 99
elif args[:2] == ["network", "rm"]:
    for name in args[2:]:
        st["networks"].pop(name, None)
sf.write_text(json.dumps(st), encoding="utf-8")
sys.exit(rc)
""",
        encoding="utf-8",
    )
    fake_docker.chmod(0o755)
    tmpdir = tmp_path / "tmpdir"
    tmpdir.mkdir()
    env = {"PATH": f"{fake_bin}:{os.environ.get('PATH', '')}", "TMPDIR": str(tmpdir)}
    r = _run_sh(
        "--bundle", str(bundle), "--suite", "regression", "--case", "f1-limits-queryable",
        "--out", str(out), env=env,
    )
    assert r.returncode != 0, _tail(r)
    assert "FORBIDDEN_SUBSTRING_FILTER" not in r.stderr, _tail(r)
    final_state = json.loads(state_file.read_text(encoding="utf-8"))
    # 必須有以 --label sw.v053.tp.run_id=... 啟動與標籤清理，不得只靠名稱
    run_calls = [c for c in final_state["calls"] if c[:1] == ["run"]]
    assert run_calls and any(
        c[i] == "--label" and c[i + 1].startswith("sw.v053.tp.run_id=")
        for c in run_calls
        for i in range(len(c) - 1)
    ), final_state["calls"]
    assert any(
        c[:2] == ["ps", "-aq"] and any(a.startswith("label=sw.v053.tp.run_id=") for a in c)
        for c in final_state["calls"]
    ), final_state["calls"]
    assert any(
        c[:3] == ["network", "ls", "-q"] and any(a.startswith("label=sw.v053.tp.run_id=") for a in c)
        for c in final_state["calls"]
    ), final_state["calls"]
    # 別人的容器與網路一個都沒少，且我方所有帶標籤的容器與網路都已清乾淨
    assert final_state["containers"] == bystander_containers, final_state["containers"]
    assert final_state["networks"] == bystander_networks, final_state["networks"]
    assert list(tmpdir.glob("sw-v053-tp-work.*")) == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_remote_tunnel_script_supports_docker_label_on_containers_and_networks():
    """remote_tunnel_test.sh 必須支援 DOCKER_LABEL 並套用於 docker network create 與 docker run。"""
    text = (REPO / "tools" / "docker" / "remote_tunnel_test.sh").read_text(encoding="utf-8")
    assert "DOCKER_LABEL" in text
    assert "--label" in text
    assert "候選核對量測" in text


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_767220f_7_default_out_dir_is_outside_repo_worktree(tmp_path: Path):
    """V053-767220f-7：不指定 --out 時，預設輸出路徑必須在 repo 工作樹之外（使用 TMPDIR），不得弄髒工作樹。"""
    bundle, _ = _make_bundle(tmp_path / "b")
    tmpdir = tmp_path / "my-tmp"
    tmpdir.mkdir()
    r = _run_sh(
        "--bundle", str(bundle), "--suite", "regression", "--case", "f1-limits-queryable",
        "--dry-run", env={"TMPDIR": str(tmpdir)},
    )
    assert r.returncode == 0, _tail(r)
    assert str(REPO / "evidence") not in r.stdout, r.stdout
    assert str(tmpdir.resolve()) in r.stdout, r.stdout


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_767220f_9_container_runner_rejects_unexpected_env_unsupported_and_bad_overall(tmp_path: Path):
    """V053-767220f-9：固定容器內若案例被 plugin 排除但不在 CONTAINER_UNSUPPORTED_REASONS，必須判 FAIL。"""
    runner = _load_container_runner_mod()
    rep = tmp_path / "report.json"
    rep.write_text(
        json.dumps({
            "overall": "FAIL",
            "results": [],
            "excluded": [
                {"id": "p0-console-raw", "kind": "env_unsupported", "reason_code": "cap_missing:tmux", "reason": "缺少 tmux"},
                {"id": "p1-hp-cycle", "kind": "env_unsupported", "reason_code": "env_unsupported:usbipd", "reason": "需要 usbipd"},
            ],
        }),
        encoding="utf-8",
    )
    obs, rep_overall = runner._parse_plugin_report(rep)
    assert rep_overall == "FAIL"
    by_id = {row["id"]: row for row in obs}
    assert by_id["p0-console-raw"]["status"] == "FAIL", by_id["p0-console-raw"]
    assert by_id["p0-console-raw"]["reason_code"] == "unexpected_env_unsupported"
    assert by_id["p1-hp-cycle"]["status"] == "ENV_UNSUPPORTED", by_id["p1-hp-cycle"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_767220f_10_container_runner_prefers_bundle_profiles_and_verifies_sha(tmp_path: Path):
    """V053-767220f-10：優先讀取候選包內的 profiles，並比對 manifest 的 assets.profiles_sha256。"""
    runner = _load_container_runner_mod()
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from sw_core import release_manifest as rm  # noqa: PLC0415

    bundle, manifest = _make_bundle(tmp_path / "b", version="0.5.2")
    prof_dir = bundle / "py" / "sw_core" / "assets" / "profiles"
    prof_dir.mkdir(parents=True)
    (prof_dir / "default.yaml").write_text("profiles:\n  prpl-template:\n    platform: prpl\n", encoding="utf-8")
    good_sha = rm.tree_sha256(str(prof_dir))
    manifest["components"]["assets"] = {"profiles_sha256": good_sha}
    (bundle / "release-manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")

    default_yaml, asset_meta, errs = runner._resolve_bundle_profiles(bundle)
    assert default_yaml == prof_dir / "default.yaml"
    assert asset_meta["profiles_source"] == "bundle:py"
    assert asset_meta["profiles_tree_sha256"] == good_sha
    assert errs == []

    # 竄改 bundle 內的 default.yaml → 必須抓出與 manifest.assets.profiles_sha256 不符
    (prof_dir / "default.yaml").write_text("profiles:\n  tampered: {}\n", encoding="utf-8")
    _, _, bad_errs = runner._resolve_bundle_profiles(bundle)
    assert bad_errs, "竄改候選包 profiles 卻未檢出 profiles_sha256 不符"


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_fake_board_strip_cpr_queries_and_bounded_wire_drop(monkeypatch: pytest.MonkeyPatch):
    """假板過濾 ash 游標查詢（含跨 chunk 切分），且無讀者時 write_wire_bounded 有界丟棄不無限卡鎖（V053-767220f-11／V053-dab4b0c-7）。"""
    fb = _load_fake_board_core_mod()
    out1, pend1 = fb.strip_cpr_queries(b"root@prplOS:/# \x1b[")
    assert out1 == b"root@prplOS:/# "
    assert pend1 == b"\x1b["
    out2, pend2 = fb.strip_cpr_queries(b"6nhello\x1b[31mred\x1b[6n", pend1)
    assert out2 == b"hello\x1b[31mred"
    assert pend2 == b""

    # 測試 write_wire_bounded 遇到持續 BlockingIOError（無讀者）時有界返回，不無限阻塞持鎖（無 POSIX 相依）
    stop = fb.threading.Event()
    lock = fb.threading.Lock()
    pacer = fb.BaudPacer(baud=115200, burst_bytes=1024, clock=lambda: 0.0, sleeper=lambda _: None)
    writes = 0

    def always_block(_buf: memoryview) -> int:
        nonlocal writes
        writes += 1
        raise BlockingIOError(11, "Resource temporarily unavailable")

    fb.write_wire_bounded(
        b"noise-without-reader\n",
        write_fn=always_block,
        wait_writable_fn=lambda _timeout: False,
        pacer=pacer,
        stop=stop,
        lock=lock,
    )
    assert 1 <= writes <= 10, f"無讀者時應有界放棄而非無限重試：{writes}"
    assert not lock.locked()


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_uart_harness_uses_real_echo_without_exec_prefix():
    """rm-topo 假 target 回顯不得帶 EXEC: 前綴（對齊 E-1 與 BC-22）。"""
    text = (REPO / "tools" / "docker" / "uart_harness.py").read_text(encoding="utf-8")
    assert 'EXEC:{cmd}' not in text
    assert '"{cmd}\\r\\nRESULT:{cmd}:OK\\r\\nroot@prplOS:/# "' in text


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_p1_con_busy_sends_full_line_then_judges_only_by_interactive_open_replies(monkeypatch: pytest.MonkeyPatch):
    """BC-27：p1-con-busy 先送 `echo …` 加 Enter，再只憑 interactive-open 回覆判定（SESSION_BUSY 等待、SESSION_INTERACTIVE_BUSY 通過）；不讀 WAL。"""
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from realhw.cases import p1_console  # noqa: PLC0415

    clock = [0.0]
    monkeypatch.setattr(p1_console.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(p1_console.time, "sleep", lambda dt: clock.__setitem__(0, clock[0] + dt))
    events: list[tuple[str, str]] = []
    opens = [0]

    class FakeHuman:
        kind = "telnet"

        def open(self, _com: str) -> None:
            events.append(("open", _com))

        def send_text(self, text: str) -> None:
            events.append(("text", text))

        def send_key(self, key: str) -> None:
            events.append(("key", key))

        def close(self) -> None:
            events.append(("close", ""))

    class FakeSw:
        def run(self, *args: str, **_kw: Any) -> dict[str, Any]:
            events.append(("sw", " ".join(args[:2])))
            if args[:2] == ("session", "console-list"):
                return {"ok": True, "consoles": [{"client_id": "c1", "interactive_owner": True}]}
            if args[:2] == ("session", "interactive-open"):
                opens[0] += 1
                if opens[0] < 3:
                    return {"ok": False, "error_code": "SESSION_BUSY", "detail": {"reason": "human_line_in_flight"}}
                return {"ok": False, "error_code": "SESSION_INTERACTIVE_BUSY"}
            return {"ok": True}

    ctx = SimpleNamespace(human=lambda *_a: FakeHuman(), sw=FakeSw(), note=lambda *_a: None)
    res = p1_console.p1_con_busy(ctx)
    assert res.verdict == "PASS", res
    idx_text = next(i for i, e in enumerate(events) if e[0] == "text")
    idx_open = next(i for i, e in enumerate(events) if e == ("sw", "session interactive-open"))
    assert ("key", "Enter") in events[idx_text:idx_open], f"送出 interactive-open 前未補 Enter：{events}"
    assert opens[0] == 3
    assert not any(e[1] in ("wal export", "wal current-seq", "profile test") for e in events if e[0] == "sw"), events


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_p1_ho_cycle_waits_for_external_holder_pid_exit(monkeypatch: pytest.MonkeyPatch):
    """p1-ho-cycle 結束外部 minicom 時必須以真實等待函式等到持有 tty 的 PID 退出（T5：不 mock 等待函式）。"""
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from realhw.cases import p1_handoff  # noqa: PLC0415

    clock = [0.0]
    killed_at: list[float] = []
    attach_times: list[float] = []
    monkeypatch.setattr(p1_handoff.time, "monotonic", lambda: clock[0])
    monkeypatch.setattr(p1_handoff.time, "sleep", lambda dt: clock.__setitem__(0, clock[0] + dt))

    pane_pid, holder_pid = 42400, 42424

    def fake_state(pid: int) -> str | None:
        if not killed_at:
            return "S" if pid in (pane_pid, holder_pid) else None
        if pid == pane_pid:
            return None
        if pid == holder_pid:
            return "S" if (clock[0] - killed_at[0]) < 2.6 else None
        return None

    monkeypatch.setattr(p1_handoff, "_read_ppid_map", lambda: {pane_pid: 1, holder_pid: pane_pid})
    monkeypatch.setattr(p1_handoff, "_pid_state", fake_state)
    monkeypatch.setattr(p1_handoff, "_pane_holder_pids", lambda _pane, _dev: {holder_pid})

    class FakeTmux:
        def name(self, tag: str) -> str:
            return f"ses-{tag}"

        def new(self, _ses: str, _cmd: str) -> None:
            pass

        def pane_pid(self, _ses: str) -> str:
            return str(pane_pid)

        def kill(self, _ses: str) -> None:
            killed_at.append(clock[0])

    released = [False]

    class FakeSw:
        def session(self, com: str) -> dict[str, Any]:
            st = "RELEASED" if (com == "COM1" and released[0]) else "READY"
            return {"attached_real_path": "/nonexistent/pts9", "state": st}

        def run(self, *args: str) -> dict[str, Any]:
            if args[:2] == ("device", "release"):
                released[0] = True
                return {"ok": True}
            if args[:2] == ("device", "attach"):
                if "--force" in args:
                    released[0] = False
                    return {"ok": True}
                attach_times.append(clock[0])
                if fake_state(holder_pid) is not None:
                    return {"ok": False, "error_code": "DEVICE_STILL_HELD", "pids": [holder_pid], "holder_unknown": False}
                released[0] = False
                return {"ok": True}
            return {"ok": True}

        def wait_state(self, com: str, want: str, timeout_s: float = 60.0) -> bool:
            return self.session(com).get("state") == want

    ctx = SimpleNamespace(
        cfg={"timeouts": {"ready_wait_s": 5}},
        tmux=FakeTmux(),
        sw=FakeSw(),
        note=lambda *_a: None,
    )
    res = p1_handoff.p1_ho_cycle(ctx)
    assert res.verdict == "PASS", res
    assert len(attach_times) == 2 and killed_at and (attach_times[1] - killed_at[0]) >= 2.6, (killed_at, attach_times)


# ---------------------------------------------------------------- 8. 第二輪審查回歸測試（V053-dab4b0c-1～7）


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_dab4b0c_1_container_nonzero_exit_after_valid_sub_report_is_fail(tmp_path: Path):
    """V053-dab4b0c-1：容器寫出完全有效的 PASS 子報告後以 125 結束，入口產出的 JSON／MD 必須判 FAIL 並保留 125。"""
    bundle, manifest = _make_bundle(tmp_path / "bundle", version="0.5.2")
    out = tmp_path / "out"
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    fp = manifest["components"]["daemon"]["code_fingerprint"]
    daemon_sha = manifest["components"]["daemon"]["launcher"]["sha256"]
    cli_sha = manifest["components"]["cli"]["sha256"]
    fake_docker = fake_bin / "docker"
    fake_docker.write_text(
        f"""#!/usr/bin/env python3
import json, pathlib, sys
args = sys.argv[1:]
if not args or args[0] in ("info", "build", "rm", "image", "ps", "network"):
    sys.exit(0)
if args[0] == "run":
    out_dir = None
    run_id = ""
    shard = ""
    for i, a in enumerate(args):
        if a == "--mount" and "target=/out" in args[i + 1]:
            for part in args[i + 1].split(","):
                if part.startswith("source="):
                    out_dir = pathlib.Path(part.split("=", 1)[1])
        elif a == "--run-id":
            run_id = args[i + 1]
        elif a == "--shard":
            shard = args[i + 1]
    assert out_dir is not None and run_id and shard
    (out_dir / f"container-results-{{shard}}.json").write_text(
        json.dumps({{
            "run_id": run_id,
            "shard": shard,
            "subject": {{
                "implementation": "rust",
                "version": "0.5.2",
                "code_fingerprint": {fp!r},
                "image_sha256": {daemon_sha!r},
                "cli_sha256": {cli_sha!r},
            }},
            "assets": {{
                "profiles_source": "bundle:py",
                "profiles_tree_sha256": "a" * 64,
                "default_yaml_sha256": "b" * 64,
                "tools_source": "bundle:py",
            }},
            "candidate_errors": [],
            "runner_errors": [],
            "observations": [
                {{"id": "f1-limits-queryable", "status": "PASS", "category": "", "reason_code": "", "reason": "", "duration_s": 0.2}}
            ],
        }}),
        encoding="utf-8",
    )
    sys.exit(125)
sys.exit(0)
""",
        encoding="utf-8",
    )
    fake_docker.chmod(0o755)
    tmpdir = tmp_path / "tmpdir"
    tmpdir.mkdir()
    env = {"PATH": f"{fake_bin}:{os.environ.get('PATH', '')}", "TMPDIR": str(tmpdir)}
    r = _run_sh(
        "--bundle", str(bundle), "--suite", "regression", "--case", "f1-limits-queryable",
        "--out", str(out), env=env,
    )
    assert r.returncode != 0, _tail(r)
    doc = json.loads((out / "testpilot-report.json").read_text(encoding="utf-8"))
    md = (out / "testpilot-report.md").read_text(encoding="utf-8")
    assert doc["overall"] == "FAIL", doc
    assert {"name": "container-regression", "rc": 125} in doc.get("steps", []), doc.get("steps")
    assert any("container-regression" in e and "125" in e for e in doc.get("integrity_errors", [])), doc
    assert "**FAIL**" in md and "`container-regression`=125" in md, md


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_dab4b0c_1_rm_topo_nonzero_exit_after_valid_sub_report_is_fail(tmp_path: Path):
    """V053-dab4b0c-1：rm-topo 子步驟寫出有效 PASS 子報告後以 42 結束，入口必須保留 42 並判 FAIL。"""
    bundle, manifest = _make_bundle(tmp_path / "bundle", version="0.5.2")
    out = tmp_path / "out"
    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    fp = manifest["components"]["daemon"]["code_fingerprint"]
    daemon_sha = manifest["components"]["daemon"]["launcher"]["sha256"]
    cli_sha = manifest["components"]["cli"]["sha256"]
    fake_docker = fake_bin / "docker"
    fake_docker.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    fake_docker.chmod(0o755)

    fake_py = fake_bin / "python3"
    fake_py.write_text(
        f"""#!{sys.executable}
import json, os, pathlib, sys
args = sys.argv[1:]
if len(args) >= 2 and args[0] == "-m" and args[1] == "scripts.docker.run_rm_topo":
    out_dir = None
    run_id = ""
    for i, a in enumerate(args):
        if a == "--out":
            out_dir = pathlib.Path(args[i + 1])
        elif a == "--run-id":
            run_id = args[i + 1]
    assert out_dir is not None and run_id
    out_dir.mkdir(parents=True, exist_ok=True)
    subj = {{
        "implementation": "rust",
        "version": "0.5.2",
        "code_fingerprint": {fp!r},
        "image_sha256": {daemon_sha!r},
        "cli_sha256": {cli_sha!r},
    }}
    (out_dir / "rm-topo-results.json").write_text(
        json.dumps({{
            "run_id": run_id,
            "shard": "rm-topo",
            "subject": subj,
            "topology_subjects": {{"rm-topo-direct": subj}},
            "candidate_errors": [],
            "runner_errors": [],
            "observations": [
                {{"id": "rm-topo-direct", "status": "PASS", "category": "", "reason_code": "", "reason": "", "duration_s": 0.2}}
            ],
        }}),
        encoding="utf-8",
    )
    sys.exit(42)
os.execv({sys.executable!r}, [{sys.executable!r}, *args])
""",
        encoding="utf-8",
    )
    fake_py.chmod(0o755)
    tmpdir = tmp_path / "tmpdir"
    tmpdir.mkdir()
    env = {"PATH": f"{fake_bin}:{os.environ.get('PATH', '')}", "TMPDIR": str(tmpdir)}
    r = _run_sh(
        "--bundle", str(bundle), "--suite", "rm-topo", "--case", "rm-topo-direct",
        "--out", str(out), env=env,
    )
    assert r.returncode != 0, _tail(r)
    doc = json.loads((out / "testpilot-report.json").read_text(encoding="utf-8"))
    md = (out / "testpilot-report.md").read_text(encoding="utf-8")
    assert doc["overall"] == "FAIL", doc
    assert {"name": "rm-topo", "rc": 42} in doc.get("steps", []), doc.get("steps")
    assert any("rm-topo" in e and "42" in e for e in doc.get("integrity_errors", [])), doc
    assert "**FAIL**" in md and "`rm-topo`=42" in md, md


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("drop_step", ["build-testpilot", "container-regression", "build-rm-topo", "rm-topo"])
def test_v053_dab4b0c_1_missing_required_step_exit_code_fails_aggregate(tmp_path: Path, drop_step: str):
    """T1：彙整端缺少任一必要子步驟的結束碼時，一律 FAIL 並點出缺少哪一項。"""
    mod = _load_report_mod()
    bundle, manifest = _make_bundle(tmp_path / "b", version="0.5.2")
    subj = {
        "implementation": "rust",
        "version": "0.5.2",
        "code_fingerprint": manifest["components"]["daemon"]["code_fingerprint"],
        "image_sha256": manifest["components"]["daemon"]["launcher"]["sha256"],
        "cli_sha256": manifest["components"]["cli"]["sha256"],
    }
    sub_reg = tmp_path / "container-results-regression.json"
    sub_reg.write_text(
        json.dumps({
            "run_id": "run-step-check",
            "shard": "regression",
            "subject": subj,
            "assets": {
                "profiles_source": "bundle:py",
                "profiles_tree_sha256": "a" * 64,
                "default_yaml_sha256": "b" * 64,
                "tools_source": "bundle:py",
            },
            "candidate_errors": [],
            "runner_errors": [],
            "observations": [{"id": "f1-limits-queryable", "status": "PASS", "duration_s": 0.1}],
        }),
        encoding="utf-8",
    )
    sub_rm = tmp_path / "rm-topo-results.json"
    sub_rm.write_text(
        json.dumps({
            "run_id": "run-step-check",
            "shard": "rm-topo",
            "subject": subj,
            "topology_subjects": {"rm-topo-direct": subj},
            "candidate_errors": [],
            "runner_errors": [],
            "observations": [{"id": "rm-topo-direct", "status": "PASS", "duration_s": 0.1}],
        }),
        encoding="utf-8",
    )
    all_steps = [
        "build-testpilot=0",
        "container-regression=0",
        "build-rm-topo=0",
        "rm-topo=0",
    ]
    kept = [s for s in all_steps if not s.startswith(f"{drop_step}=")]
    argv = [
        "aggregate",
        "--bundle", str(bundle),
        "--suite", "all",
        "--case", "f1-limits-queryable",
        "--case", "rm-topo-direct",
        "--input", str(sub_reg),
        "--input", str(sub_rm),
        "--out", str(tmp_path / f"out-{drop_step}"),
        "--run-id", "run-step-check",
    ]
    for st in kept:
        argv.extend(["--step", st])
    rc = mod.main(argv)
    assert rc == 1
    rep = json.loads((tmp_path / f"out-{drop_step}" / "testpilot-report.json").read_text(encoding="utf-8"))
    assert rep["overall"] == "FAIL", rep
    assert any(drop_step in e for e in rep["integrity_errors"]), rep["integrity_errors"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("unmeasured_shard", ["rm-topo", "realhw"])
def test_v053_dab4b0c_2_unmeasured_shard_cannot_borrow_other_shard_identity(
    tmp_path: Path, unmeasured_shard: str
):
    """V053-dab4b0c-2：任一分片無受測身分量測（subject={}）時，絕不得借用其他分片的身分過關。"""
    mod = _load_report_mod()
    bundle, manifest = _make_bundle(tmp_path / "b", version="0.5.2")
    subj = {
        "implementation": "rust",
        "version": "0.5.2",
        "code_fingerprint": manifest["components"]["daemon"]["code_fingerprint"],
        "image_sha256": manifest["components"]["daemon"]["launcher"]["sha256"],
        "cli_sha256": manifest["components"]["cli"]["sha256"],
    }
    good_assets = {
        "profiles_source": "bundle:py",
        "profiles_tree_sha256": "a" * 64,
        "default_yaml_sha256": "b" * 64,
        "tools_source": "bundle:py",
    }
    sub_reg = tmp_path / "container-results-regression.json"
    sub_reg.write_text(
        json.dumps({
            "run_id": "run-c8-borrow",
            "shard": "regression",
            "subject": subj,
            "assets": good_assets,
            "candidate_errors": [],
            "runner_errors": [],
            "observations": [{"id": "f1-limits-queryable", "status": "PASS", "duration_s": 0.1}],
        }),
        encoding="utf-8",
    )
    if unmeasured_shard == "rm-topo":
        sub2 = tmp_path / "rm-topo-results.json"
        sub2.write_text(
            json.dumps({
                "run_id": "run-c8-borrow",
                "shard": "rm-topo",
                "subject": {},
                "candidate_errors": [],
                "runner_errors": [],
                "observations": [{"id": "rm-topo-direct", "status": "PASS", "duration_s": 0.1}],
            }),
            encoding="utf-8",
        )
        case2 = "rm-topo-direct"
        steps = ["build-testpilot=0", "container-regression=0", "build-rm-topo=0", "rm-topo=0"]
    else:
        sub2 = tmp_path / "container-results-realhw.json"
        sub2.write_text(
            json.dumps({
                "run_id": "run-c8-borrow",
                "shard": "realhw",
                "subject": {},
                "assets": good_assets,
                "candidate_errors": [],
                "runner_errors": [],
                "observations": [{"id": "p0-doctor", "status": "PASS", "duration_s": 0.1}],
            }),
            encoding="utf-8",
        )
        case2 = "p0-doctor"
        steps = ["build-testpilot=0", "container-regression=0", "container-realhw=0"]

    out_dir = tmp_path / f"out-{unmeasured_shard}"
    argv = [
        "aggregate",
        "--bundle", str(bundle),
        "--suite", "all",
        "--case", "f1-limits-queryable",
        "--case", case2,
        "--input", str(sub_reg),
        "--input", str(sub2),
        "--out", str(out_dir),
        "--run-id", "run-c8-borrow",
    ]
    for st in steps:
        argv.extend(["--step", st])
    rc = mod.main(argv)
    assert rc == 1
    rep = json.loads((out_dir / "testpilot-report.json").read_text(encoding="utf-8"))
    assert rep["overall"] == "FAIL", rep
    assert any(unmeasured_shard in e for e in rep["integrity_errors"]), rep["integrity_errors"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_dab4b0c_2_rm_topo_pass_topology_without_own_measurement_is_fail(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """V053-dab4b0c-2：rm-topo 多拓樸中若有一個 PASS 拓樸缺獨立量測，必判 FAIL；既有 FAIL 缺量測不借用旁案身分。"""
    rm_mod = _load_rm_topo_mod()
    rep_mod = _load_report_mod()
    bundle, manifest = _make_bundle(tmp_path / "b", version="0.5.2")
    measured = {
        "implementation": "rust",
        "version": "0.5.2",
        "code_fingerprint": manifest["components"]["daemon"]["code_fingerprint"],
        "image_sha256": manifest["components"]["daemon"]["launcher"]["sha256"],
        "cli_sha256": manifest["components"]["cli"]["sha256"],
    }
    monkeypatch.setattr(
        rm_mod.subprocess,
        "run",
        lambda argv, *a, **k: subprocess.CompletedProcess(argv, 0, stdout="", stderr=""),
    )

    # 情境 A：direct 有量測 PASS，nat-host 沒印量測卻 PASS → 必須指出 rm-topo-nat-host 並令彙整 FAIL
    def fake_pass_missing(ctx, topo: str):
        if topo == "direct":
            ctx.note(f"{topo}.log", f"[serialwrap]   候選核對量測：{json.dumps(measured, sort_keys=True)}\n")
        else:
            ctx.note(f"{topo}.log", "[serialwrap] === 拓樸 2／NAT→host：PASS ===\n")
        return rm_mod.harness.CaseResult("PASS", reason="ok")

    monkeypatch.setattr(rm_mod.remote, "_run_candidate_topology", fake_pass_missing)
    out_a = tmp_path / "out-a"
    rc = rm_mod.main([
        "--bundle", str(bundle),
        "--out", str(out_a),
        "--image-tag", "sw-v053-tp-img",
        "--container-prefix", "sw-v053-tp-aa",
        "--network-prefix", "sw-v053-tp-aa",
        "--case", "rm-topo-direct",
        "--case", "rm-topo-nat-host",
        "--run-id", "run-rm-unmeasured-pass",
    ])
    assert rc == 0
    sub_a = json.loads((out_a / "rm-topo-results.json").read_text(encoding="utf-8"))
    assert sub_a.get("topology_subjects", {}).get("rm-topo-direct") == measured, sub_a
    assert sub_a.get("topology_subjects", {}).get("rm-topo-nat-host") == {}, sub_a
    assert any("rm-topo-nat-host" in e for e in sub_a.get("candidate_errors", [])), sub_a

    agg_rc = rep_mod.main([
        "aggregate",
        "--bundle", str(bundle),
        "--suite", "rm-topo",
        "--case", "rm-topo-direct",
        "--case", "rm-topo-nat-host",
        "--input", str(out_a / "rm-topo-results.json"),
        "--out", str(out_a),
        "--run-id", "run-rm-unmeasured-pass",
        "--step", "build-rm-topo=0",
        "--step", "rm-topo=0",
    ])
    assert agg_rc == 1
    rep_a = json.loads((out_a / "testpilot-report.json").read_text(encoding="utf-8"))
    assert rep_a["overall"] == "FAIL", rep_a
    assert any("rm-topo-nat-host" in e for e in rep_a["integrity_errors"]), rep_a["integrity_errors"]

    # 情境 B：direct 有量測 PASS，nat-host 原本就 FAIL 且未量測 → 保留 FAIL 且不借用 direct 身分
    def fake_fail_unmeasured(ctx, topo: str):
        if topo == "direct":
            ctx.note(f"{topo}.log", f"[serialwrap]   候選核對量測：{json.dumps(measured, sort_keys=True)}\n")
            return rm_mod.harness.CaseResult("PASS", reason="ok")
        ctx.note(f"{topo}.log", "[serialwrap] FAIL: uart harness timeout\n")
        return rm_mod.harness.CaseResult("FAIL", reason="timeout", category="environment", reason_code="harness_not_ready")

    monkeypatch.setattr(rm_mod.remote, "_run_candidate_topology", fake_fail_unmeasured)
    out_b = tmp_path / "out-b"
    rm_mod.main([
        "--bundle", str(bundle),
        "--out", str(out_b),
        "--image-tag", "sw-v053-tp-img",
        "--container-prefix", "sw-v053-tp-bb",
        "--network-prefix", "sw-v053-tp-bb",
        "--case", "rm-topo-direct",
        "--case", "rm-topo-nat-host",
        "--run-id", "run-rm-fail-keep",
    ])
    sub_b = json.loads((out_b / "rm-topo-results.json").read_text(encoding="utf-8"))
    assert sub_b.get("topology_subjects", {}).get("rm-topo-nat-host") == {}, sub_b
    assert not any("rm-topo-nat-host" in e for e in sub_b.get("candidate_errors", [])), sub_b


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    "mutation",
    [
        "none",
        "missing_cli_sha_in_container",
        "wrong_cli_sha_in_topo",
        "missing_profiles_in_second_shard",
        "wrong_profiles_sha_in_second_shard",
        "missing_topology_subjects_map",
        "wrong_daemon_fp_in_second_shard",
    ],
)
def test_v053_dab4b0c_2_t2_per_shard_and_topo_identity_conditions(tmp_path: Path, mutation: str):
    """T1／T2／審查第 1 項：報告得到 PASS 的每一項身分證據（CLI、daemon、profiles、逐拓樸）逐一拿掉皆必 FAIL。"""
    mod = _load_report_mod()
    bundle, manifest = _make_bundle(tmp_path / "b", version="0.5.2")
    profiles_sha = "c" * 64
    manifest["components"]["assets"] = {"profiles_sha256": profiles_sha}
    (bundle / "release-manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")

    base_subj = {
        "implementation": "rust",
        "version": "0.5.2",
        "code_fingerprint": manifest["components"]["daemon"]["code_fingerprint"],
        "image_sha256": manifest["components"]["daemon"]["launcher"]["sha256"],
        "cli_sha256": manifest["components"]["cli"]["sha256"],
    }
    base_assets = {
        "profiles_source": "bundle:py",
        "profiles_tree_sha256": profiles_sha,
        "default_yaml_sha256": "d" * 64,
        "tools_source": "bundle:py",
    }
    reg_subj = dict(base_subj)
    realhw_subj = dict(base_subj)
    realhw_assets = dict(base_assets)
    topo_subj = dict(base_subj)
    include_topo_map = True

    if mutation == "missing_cli_sha_in_container":
        reg_subj.pop("cli_sha256")
    elif mutation == "wrong_cli_sha_in_topo":
        topo_subj["cli_sha256"] = "0" * 64
    elif mutation == "missing_profiles_in_second_shard":
        realhw_assets = {}
    elif mutation == "wrong_profiles_sha_in_second_shard":
        realhw_assets["profiles_tree_sha256"] = "e" * 64
    elif mutation == "missing_topology_subjects_map":
        include_topo_map = False
    elif mutation == "wrong_daemon_fp_in_second_shard":
        realhw_subj["code_fingerprint"] = "000000000000"

    sub_reg = tmp_path / "container-results-regression.json"
    sub_reg.write_text(
        json.dumps({
            "run_id": "run-t2",
            "shard": "regression",
            "subject": reg_subj,
            "assets": base_assets,
            "candidate_errors": [],
            "runner_errors": [],
            "observations": [{"id": "f1-limits-queryable", "status": "PASS", "duration_s": 0.1}],
        }),
        encoding="utf-8",
    )
    sub_realhw = tmp_path / "container-results-realhw.json"
    sub_realhw.write_text(
        json.dumps({
            "run_id": "run-t2",
            "shard": "realhw",
            "subject": realhw_subj,
            "assets": realhw_assets,
            "candidate_errors": [],
            "runner_errors": [],
            "observations": [{"id": "p0-doctor", "status": "PASS", "duration_s": 0.1}],
        }),
        encoding="utf-8",
    )
    rm_doc: dict[str, Any] = {
        "run_id": "run-t2",
        "shard": "rm-topo",
        "subject": dict(base_subj),
        "candidate_errors": [],
        "runner_errors": [],
        "observations": [{"id": "rm-topo-direct", "status": "PASS", "duration_s": 0.1}],
    }
    if include_topo_map:
        rm_doc["topology_subjects"] = {"rm-topo-direct": topo_subj}
        rm_doc["topology_profiles"] = {"rm-topo-direct": {
            "profiles_source": "bundle:py",
            "profiles_tree_sha256": profiles_sha,
            "effective_profile_source": "generated:func-test/lib/daemon_harness.py",
            "effective_profile_sha256": "e" * 64,
        }}
    sub_rm = tmp_path / "rm-topo-results.json"
    sub_rm.write_text(json.dumps(rm_doc), encoding="utf-8")

    out_dir = tmp_path / f"out-{mutation}"
    rc = mod.main([
        "aggregate",
        "--bundle", str(bundle),
        "--suite", "all",
        "--case", "f1-limits-queryable",
        "--case", "p0-doctor",
        "--case", "rm-topo-direct",
        "--input", str(sub_reg),
        "--input", str(sub_realhw),
        "--input", str(sub_rm),
        "--out", str(out_dir),
        "--run-id", "run-t2",
        "--step", "build-testpilot=0",
        "--step", "container-regression=0",
        "--step", "container-realhw=0",
        "--step", "build-rm-topo=0",
        "--step", "rm-topo=0",
    ])
    rep = json.loads((out_dir / "testpilot-report.json").read_text(encoding="utf-8"))
    if mutation == "none":
        assert rc == 0 and rep["overall"] == "PASS", rep
        return
    assert rc == 1 and rep["overall"] == "FAIL", f"突變 {mutation} 竟判 PASS：{rep}"
    assert rep["integrity_errors"], rep


def _make_python_launcher_bundle(root: Path, *, version: str = "0.5.3") -> tuple[Path, dict[str, Any]]:
    """建立含固定啟動檔（E3）的 Python 候選安裝包。"""
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from tools.stage3 import python_launcher  # noqa: PLC0415

    (root / "bin").mkdir(parents=True, exist_ok=True)
    (root / "py" / "bin").mkdir(parents=True, exist_ok=True)
    cli = root / "bin" / "serialwrap"
    launcher = root / "bin" / "serialwrapd"
    runtime = root / "py" / "bin" / "python3"
    script = root / "py" / "serialwrapd.py"

    cli.write_bytes(f"#!/bin/sh\necho serialwrap {version}\n".encode("utf-8"))
    launcher.write_bytes(b"#!/bin/sh\nexec \"$(dirname \"$0\")/../py/bin/python3\" -I -B \"$(dirname \"$0\")/../py/serialwrapd.py\"\n")
    runtime.write_bytes((REPO / "scripts" / "rust" / "bundle-python3-launcher").read_bytes())
    script.write_bytes(b"# fake python daemon\n")
    for p in (cli, launcher, runtime):
        p.chmod(0o755)

    cli_sha = hashlib.sha256(cli.read_bytes()).hexdigest()
    launcher_sha = hashlib.sha256(launcher.read_bytes()).hexdigest()
    runtime_sha = hashlib.sha256(runtime.read_bytes()).hexdigest()
    assert runtime_sha == python_launcher.LAUNCHER_SHA256
    fp = "a1b2c3d4e5f6"
    manifest: dict[str, Any] = {
        "schema_version": 1,
        "bundle_version": version,
        "stage": "1",
        "git_revision": "0" * 40,
        "components": {
            "cli": {"implementation": "rust", "version": version, "path": "bin/serialwrap", "sha256": cli_sha},
            "daemon": {
                "implementation": "python",
                "version": version,
                "code_fingerprint": fp,
                "launcher": {"path": "bin/serialwrapd", "sha256": launcher_sha},
                "runtime": {"path": "py/bin/python3", "python_version": "3.12.3", "sha256": runtime_sha},
                "entry": ["py/bin/python3", "-I", "-B", "py/serialwrapd.py"],
            },
            "assets": {"profiles_sha256": "a" * 64},  # 候選必須宣告 profiles 摘要（V053-87074e6-1）
        },
        "pairing": {"rule": "exact", "cli_version": version, "daemon_version": version},
    }
    (root / "release-manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    return root, manifest


@pytest.mark.posix_only
@pytest.mark.process_rpc
@pytest.mark.parametrize("scenario", ["ok", "no_profile_dir_in_cmdline", "no_generated_profile", "shipped_profiles_mismatch"])
def test_v053_dab4b0c_3_python_launcher_rm_topo_flows_runtime_sha_to_aggregate(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, scenario: str
):
    """V053-dab4b0c-3：ok_launcher 實測 runtime_sha256 從 remote_tunnel_test.sh 一路傳到 run_rm_topo 與最終彙整 PASS。"""
    import base64

    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from tools.stage3 import python_launcher  # noqa: PLC0415

    rm_mod = _load_rm_topo_mod()
    rep_mod = _load_report_mod()
    bundle, manifest = _make_python_launcher_bundle(tmp_path / "py-bundle", version="0.5.3")
    fp = manifest["components"]["daemon"]["code_fingerprint"]
    cli_sha = manifest["components"]["cli"]["sha256"]
    host_py = python_launcher.interpreter_realpath()
    host_py_fake_sha = "1" * 64  # 與 LAUNCHER_SHA256 刻意不同
    cmdline_b64 = base64.b64encode(
        b"/opt/sw-bundle/py/bin/python3\x00-I\x00-B\x00/opt/sw-bundle/py/serialwrapd.py\x00"
        + (b"" if scenario == "no_profile_dir_in_cmdline" else b"--profile-dir\x00/tmp/sw-harness/config/profiles\x00")
    ).decode("ascii")
    # V053-5d631ff-2：候選包自帶出貨 profiles，manifest 宣告其樹摘要；容器內 daemon 另有生成的 func-test.yaml。
    from sw_core import release_manifest as sw_manifest  # noqa: PLC0415

    shipped = bundle / "py" / "sw_core" / "assets" / "profiles"
    shipped.mkdir(parents=True)
    (shipped / "default.yaml").write_text("defaults: {}\nprofiles: {}\n", encoding="utf-8")
    shipped_sha = sw_manifest.tree_sha256(str(shipped))
    declared_sha = "0" * 64 if scenario == "shipped_profiles_mismatch" else shipped_sha
    manifest["components"]["assets"] = {"profiles_sha256": declared_sha}
    (bundle / "release-manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    effective_sha = "9" * 64

    fake_bin = tmp_path / "fake-bin"
    fake_bin.mkdir()
    fake_docker = fake_bin / "docker"
    fake_docker.write_text(
        f"""#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
joined = " ".join(args)
if not args or args[0] in ("info", "build", "rm", "network", "run", "ps"):
    sys.exit(0)
if args[0] == "exec":
    if "test -f " in joined and "/sw-uart.env" in joined:
        sys.exit(0)
    if "cat " in joined and "/sw-uart.env" in joined:
        print("export SERIALWRAP_RUN_DIR=/tmp/run")
        sys.exit(0)
    if "sha256sum -- *" in joined:
        print("{effective_sha}  {'other.yaml' if scenario == 'no_generated_profile' else 'func-test.yaml'}")
        sys.exit(0)
    if "readlink /proc/88/exe" in joined:
        print({host_py!r})
        sys.exit(0)
    if "sha256sum /proc/88/exe" in joined:
        print("{host_py_fake_sha}  -")
        sys.exit(0)
    if "base64 -w0 /proc/88/cmdline" in joined:
        sys.stdout.write({cmdline_b64!r})
        sys.exit(0)
    if "--endpoint" in args and "daemon" in args and "status" in args:
        print(json.dumps({{"ok": False, "error_code": "SOCKET_ERROR"}}))
        sys.exit(0)
    if "daemon" in args and "status" in args:
        print(json.dumps({{"ok": True, "pid": 88, "version": "0.5.3", "code_fingerprint": {fp!r}}}))
        sys.exit(0)
    if "remote" in args and "status" in args:
        print(json.dumps({{"ok": True, "tunnels": []}}))
        sys.exit(0)
    if "remote" in args and "close" in args:
        print(json.dumps({{"ok": True}}))
        sys.exit(0)
    if "remote" in args:
        print(json.dumps({{"ok": True, "status": "active"}}))
        sys.exit(0)
    if "session" in args and "list" in args:
        if "tcp://127.0.0.1:7777" in joined:
            print(json.dumps({{"ok": True, "sessions": [{{"com": "COM0", "state": "READY"}}]}}))
        else:
            print(json.dumps({{"ok": False, "error_code": "SOCKET_ERROR"}}))
        sys.exit(0)
    if "cmd" in args and "submit" in args:
        print(json.dumps({{"ok": True, "cmd_id": "c1"}}))
        sys.exit(0)
    if "cmd" in args and "status" in args:
        print(json.dumps({{"ok": True, "command": {{"status": "done", "stdout": "RESULT:uname -a:OK"}}}}))
        sys.exit(0)
    if "ss" in args and "-ltn" in args:
        print("LISTEN 0 128 127.0.0.1:7777 0.0.0.0:*")
        sys.exit(0)
sys.exit(0)
""",
        encoding="utf-8",
    )
    fake_docker.chmod(0o755)
    monkeypatch.setenv("PATH", f"{fake_bin}:{os.environ.get('PATH', '')}")

    out_dir = tmp_path / "out-py-launcher"
    rc_rm = rm_mod.main([
        "--bundle", str(bundle),
        "--out", str(out_dir),
        "--image-tag", "sw-v053-tp-py-img",
        "--container-prefix", "sw-v053-tp-py",
        "--network-prefix", "sw-v053-tp-py",
        "--case", "rm-topo-direct",
        "--run-id", "run-py-launcher",
    ])
    assert rc_rm == 0
    sub_doc = json.loads((out_dir / "rm-topo-results.json").read_text(encoding="utf-8"))
    if scenario != "ok":
        # 量不到實際生效的 profiles、或出貨 profiles 與 manifest 不符：該拓樸必須 FAIL，不得留下 profiles 證據。
        assert sub_doc["observations"][0]["status"] == "FAIL", sub_doc
        assert sub_doc["topology_profiles"]["rm-topo-direct"] == {}, sub_doc
        topo_log = (out_dir / "raw-rm-topo" / "rm-topo-direct" / "direct.log").read_text(encoding="utf-8")
        expected_log = {
            "no_profile_dir_in_cmdline": "沒有 --profile-dir",
            "no_generated_profile": "func-test.yaml",
            "shipped_profiles_mismatch": "與 manifest 宣告",
        }[scenario]
        assert "候選核對：" in topo_log and expected_log in topo_log, topo_log[-600:]
        return
    assert sub_doc["observations"][0]["status"] == "PASS", sub_doc
    assert sub_doc["subject"].get("runtime_sha256") == python_launcher.LAUNCHER_SHA256, sub_doc
    assert sub_doc["subject"].get("cli_sha256") == cli_sha, sub_doc
    assert sub_doc["topology_subjects"]["rm-topo-direct"].get("runtime_sha256") == python_launcher.LAUNCHER_SHA256, sub_doc
    topo_prof = sub_doc["topology_profiles"]["rm-topo-direct"]
    assert topo_prof["profiles_tree_sha256"] == shipped_sha, sub_doc
    assert topo_prof["effective_profile_files"] == {"func-test.yaml": effective_sha}, sub_doc
    assert topo_prof["effective_profile_source"] == "generated:func-test/lib/daemon_harness.py", sub_doc
    assert not sub_doc["candidate_errors"], sub_doc

    rc_agg = rep_mod.main([
        "aggregate",
        "--bundle", str(bundle),
        "--suite", "rm-topo",
        "--case", "rm-topo-direct",
        "--input", str(out_dir / "rm-topo-results.json"),
        "--out", str(out_dir),
        "--run-id", "run-py-launcher",
        "--step", "build-rm-topo=0",
        "--step", "rm-topo=0",
    ])
    rep = json.loads((out_dir / "testpilot-report.json").read_text(encoding="utf-8"))
    assert rc_agg == 0 and rep["overall"] == "PASS", rep

    # 反例：若啟動檔 runtime_sha256 遭竄改或遺失，彙整必判 FAIL
    bad_sub = tmp_path / "rm-topo-results-bad.json"
    tampered = json.loads((out_dir / "rm-topo-results.json").read_text(encoding="utf-8"))
    tampered["subject"]["runtime_sha256"] = "0" * 64
    tampered["topology_subjects"]["rm-topo-direct"]["runtime_sha256"] = "0" * 64
    bad_sub.write_text(json.dumps(tampered), encoding="utf-8")
    out_bad = tmp_path / "out-py-bad"
    rc_bad = rep_mod.main([
        "aggregate",
        "--bundle", str(bundle),
        "--suite", "rm-topo",
        "--case", "rm-topo-direct",
        "--input", str(bad_sub),
        "--out", str(out_bad),
        "--run-id", "run-py-launcher",
        "--step", "build-rm-topo=0",
        "--step", "rm-topo=0",
    ])
    assert rc_bad == 1
    rep_bad = json.loads((out_bad / "testpilot-report.json").read_text(encoding="utf-8"))
    assert rep_bad["overall"] == "FAIL", rep_bad


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_dab4b0c_4_copy_report_tree_reports_regular_and_walk_errors(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    """V053-dab4b0c-4：_copy_report_tree 只略過已辨認特殊節點；一般檔複製／stat／目錄走訪錯誤須帶相對路徑回報。"""
    import stat

    runner = _load_container_runner_mod()
    src = tmp_path / "src"
    (src / "p0-doctor").mkdir(parents=True)
    (src / "report.json").write_text('{"overall": "PASS"}\n', encoding="utf-8")
    (src / "p0-doctor" / "doctor.json").write_text('{"ok": true}\n', encoding="utf-8")
    (src / "p0-doctor" / "pts-link").write_text("placeholder", encoding="utf-8")
    (src / "p0-doctor" / "sock-node").write_text("placeholder", encoding="utf-8")
    (src / "p0-doctor" / "chr-node").write_text("placeholder", encoding="utf-8")

    real_lstat = os.lstat

    def fake_lstat(path):
        name = Path(path).name
        st = real_lstat(path)
        if name == "pts-link":
            return SimpleNamespace(st_mode=stat.S_IFLNK | 0o777)
        if name == "sock-node":
            return SimpleNamespace(st_mode=stat.S_IFSOCK | 0o600)
        if name == "chr-node":
            return SimpleNamespace(st_mode=stat.S_IFCHR | 0o600)
        return st

    monkeypatch.setattr(runner.os, "lstat", fake_lstat)

    # 1) 正常複製：一般檔複製成功，已辨認 symlink／socket／char device 靜默略過且零錯誤
    dst_ok = tmp_path / "dst-ok"
    errs_ok = runner._copy_report_tree(src, dst_ok)
    assert errs_ok == [], errs_ok
    assert (dst_ok / "report.json").is_file()
    assert (dst_ok / "p0-doctor" / "doctor.json").is_file()
    assert not (dst_ok / "p0-doctor" / "pts-link").exists()
    assert not (dst_ok / "p0-doctor" / "sock-node").exists()
    assert not (dst_ok / "p0-doctor" / "chr-node").exists()

    # 2) 注入一般檔複製 PermissionError → 必須帶相對路徑回報錯誤
    real_copy2 = runner.shutil.copy2

    def deny_files(src_f, dst_f, *a, **k):
        if Path(src_f).name in ("report.json", "doctor.json"):
            raise PermissionError(13, "Permission denied", str(src_f))
        return real_copy2(src_f, dst_f, *a, **k)

    monkeypatch.setattr(runner.shutil, "copy2", deny_files)
    dst_bad = tmp_path / "dst-bad"
    errs_bad = runner._copy_report_tree(src, dst_bad)
    assert any("report.json" in e and "PermissionError" in e for e in errs_bad), errs_bad
    assert any("p0-doctor/doctor.json" in e and "PermissionError" in e for e in errs_bad), errs_bad

    # 3) 目錄走訪錯誤（os.walk onerror）→ 必須帶相對路徑回報
    def walk_with_err(top, *, followlinks=False, onerror=None):
        if onerror is not None:
            onerror(PermissionError(13, "Permission denied", str(Path(top) / "locked-dir")))
        return []

    monkeypatch.setattr(runner.os, "walk", walk_with_err)
    errs_walk = runner._copy_report_tree(src, tmp_path / "dst-walk")
    assert any("locked-dir" in e and "PermissionError" in e for e in errs_walk), errs_walk


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("fail_target", ["report.json", "doctor.json"])
def test_v053_dab4b0c_4_run_plugin_cases_fails_aggregate_when_evidence_copy_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, fail_target: str
):
    """V053-dab4b0c-4：report.json 或其他一般證據檔複製失敗時，不得改讀容器原檔過關，必須進 runner_errors 並令彙整 FAIL。"""
    runner = _load_container_runner_mod()
    rep_mod = _load_report_mod()
    bundle, manifest = _make_bundle(tmp_path / "b", version="0.5.2")

    home_dir = tmp_path / "home"
    work_dir = tmp_path / "work"
    raw_out = tmp_path / "out" / "raw-realhw" / "realhw"
    work_dir.mkdir(parents=True)
    env = {"HOME": str(home_dir)}

    def fake_run(argv, **kwargs):
        rep_dir = home_dir / "b-log" / "realhw-reports" / "tp-run1"
        (rep_dir / "p0-doctor").mkdir(parents=True)
        (rep_dir / "p0-doctor" / "doctor.json").write_text('{"ok": true}\n', encoding="utf-8")
        (rep_dir / "report.json").write_text(
            json.dumps({
                "overall": "PASS",
                "results": [{"id": "p0-doctor", "verdict": "PASS", "category": "", "reason_code": "", "reason": "", "duration_s": 0.2}],
                "excluded": [],
            }),
            encoding="utf-8",
        )
        return subprocess.CompletedProcess(argv, 0, stdout="ok\n", stderr="")

    monkeypatch.setattr(runner.subprocess, "run", fake_run)
    real_copy2 = runner.shutil.copy2

    def deny_target(src_f, dst_f, *a, **k):
        if Path(src_f).name == fail_target:
            raise PermissionError(13, "Permission denied", str(src_f))
        return real_copy2(src_f, dst_f, *a, **k)

    monkeypatch.setattr(runner.shutil, "copy2", deny_target)
    obs, _cli_rc, runner_errs = runner._run_plugin_cases(
        plugin_name="serialwrap_reliability",
        report_subdir="realhw-reports",
        case_ids=["p0-doctor"],
        env=env,
        work=work_dir,
        raw_out=raw_out,
    )
    assert runner_errs, f"複製 {fail_target} 失敗卻沒有記入 runner_errors"
    assert any(fail_target in e for e in runner_errs), runner_errs
    if fail_target == "report.json":
        assert obs == [], f"report.json 匯出失敗卻偷讀容器內原檔產出 obs：{obs}"

    subj = {
        "implementation": "rust",
        "version": "0.5.2",
        "code_fingerprint": manifest["components"]["daemon"]["code_fingerprint"],
        "image_sha256": manifest["components"]["daemon"]["launcher"]["sha256"],
        "cli_sha256": manifest["components"]["cli"]["sha256"],
    }
    sub_file = tmp_path / "container-results-realhw.json"
    sub_file.write_text(
        json.dumps({
            "run_id": "run-copy-fail",
            "shard": "realhw",
            "subject": subj,
            "assets": {
                "profiles_source": "bundle:py",
                "profiles_tree_sha256": "a" * 64,
                "default_yaml_sha256": "b" * 64,
                "tools_source": "bundle:py",
            },
            "candidate_errors": [],
            "runner_errors": runner_errs,
            "observations": obs,
        }),
        encoding="utf-8",
    )
    agg_out = tmp_path / f"agg-{fail_target}"
    rc = rep_mod.main([
        "aggregate",
        "--bundle", str(bundle),
        "--suite", "realhw",
        "--case", "p0-doctor",
        "--input", str(sub_file),
        "--out", str(agg_out),
        "--run-id", "run-copy-fail",
        "--step", "build-testpilot=0",
        "--step", "container-realhw=0",
    ])
    assert rc == 1
    rep = json.loads((agg_out / "testpilot-report.json").read_text(encoding="utf-8"))
    assert rep["overall"] == "FAIL", rep
    assert any(fail_target in e for e in rep["integrity_errors"]), rep["integrity_errors"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_dab4b0c_7_fake_board_core_loads_and_runs_without_posix_modules(monkeypatch: pytest.MonkeyPatch):
    """V053-dab4b0c-7／T4：模擬原生 Windows（無 fcntl／pty／termios）時，所有可攜假板單元與測試皆可載入執行。"""
    import importlib

    # 封鎖全部 POSIX 專用標準庫模組，模擬原生 Windows 環境
    posix_only_mods = ("fcntl", "pty", "termios", "grp", "pwd", "resource")
    for mod_name in posix_only_mods:
        monkeypatch.setitem(sys.modules, mod_name, None)
    for mod_name in list(sys.modules):
        if mod_name in ("scripts.docker.fake_board", "scripts.docker.fake_board_core", "fake_board_core"):
            monkeypatch.delitem(sys.modules, mod_name, raising=False)

    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    core_mod = importlib.import_module("scripts.docker.fake_board_core")
    assert hasattr(core_mod, "BaudPacer")
    assert hasattr(core_mod, "LoginGate")
    assert hasattr(core_mod, "strip_cpr_queries")
    assert hasattr(core_mod, "write_wire_bounded")

    # 直接在無 POSIX 模組狀態下執行三支 core_portable 假板測試（避免假陽性）
    test_fake_board_baud_pacer_115200_rate()
    test_fake_board_login_gate_rejects_bad_creds_and_enters_bdk_then_shell()
    test_fake_board_strip_cpr_queries_and_bounded_wire_drop(monkeypatch)


@pytest.mark.posix_only
@pytest.mark.posix_pty
def test_v053_dab4b0c_7_fake_board_posix_pty_wire_write_and_bounded_drop(monkeypatch: pytest.MonkeyPatch):
    """V053-dab4b0c-7／T4：POSIX 真實 PTY 接線測試（FakeBoard._write_wire 實寫與無讀者有界放棄）。"""
    import pty

    fb = _load_fake_board_mod()
    m_fd, s_fd = pty.openpty()
    try:
        os.set_blocking(m_fd, False)
        os.set_blocking(s_fd, False)
        board = fb.FakeBoard.__new__(fb.FakeBoard)
        board._wire_master = m_fd
        board._stop = fb.threading.Event()
        board._wire_write_lock = fb.threading.Lock()
        board._rx_pacer = fb.BaudPacer(baud=115200, burst_bytes=1024, clock=lambda: 0.0, sleeper=lambda _: None)

        board._write_wire(b"hello-pty-wire\n")
        got = os.read(s_fd, 4096)
        assert b"hello-pty-wire" in got, got
        assert not board._wire_write_lock.locked()

        # 持續 BlockingIOError（無讀者滿緩衝）時有界放棄並釋放鎖
        writes = 0

        def always_block(_fd: int, _buf: object) -> int:
            nonlocal writes
            writes += 1
            raise BlockingIOError(11, "Resource temporarily unavailable")

        monkeypatch.setattr(fb.os, "write", always_block)
        monkeypatch.setattr(fb.select, "select", lambda r, w, x, t=None: ([], [], []))
        board._write_wire(b"noise-without-reader\n")
        assert 1 <= writes <= 10, writes
        assert not board._wire_write_lock.locked()
    finally:
        for fd in (m_fd, s_fd):
            try:
                os.close(fd)
            except OSError:
                pass


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_dab4b0c_7_fake_board_standalone_script_cli_help():
    """V053-dab4b0c-7：容器內以腳本路徑直接執行 scripts/docker/fake_board.py 時仍可正常載入 fake_board_core。"""
    cp = subprocess.run(
        [sys.executable, str(FAKE_BOARD_PATH), "--help"],
        capture_output=True,
        text=True,
        timeout=15,
        check=False,
    )
    assert cp.returncode == 0, _tail(cp)
    assert "--cpr-query" in cp.stdout, cp.stdout


# ---------------------------------------------------------------- 9. 第三輪審查回歸測試（V053-5d631ff-1～6）
# 防護範圍：測試台防「意外」（子步驟失敗、檔案沒產生、跑錯版本、漏跑、等錯條件），不防刻意竄改子報告。


def _fix3_setup(tmp_path: Path) -> tuple[Path, dict[str, Any], str]:
    """建立宣告 profiles 摘要的 Rust 候選包；回傳 (bundle, manifest, profiles_sha)。"""
    bundle, manifest = _make_bundle(tmp_path / "bundle", version="0.5.2")
    profiles_sha = "c" * 64
    manifest["components"]["assets"] = {"profiles_sha256": profiles_sha}
    (bundle / "release-manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    return bundle, manifest, profiles_sha


def _fix3_subject(manifest: dict[str, Any]) -> dict[str, Any]:
    return {
        "implementation": "rust",
        "version": "0.5.2",
        "code_fingerprint": manifest["components"]["daemon"]["code_fingerprint"],
        "image_sha256": manifest["components"]["daemon"]["launcher"]["sha256"],
        "cli_sha256": manifest["components"]["cli"]["sha256"],
    }


def _fix3_docs(manifest: dict[str, Any], profiles_sha: str, run_id: str) -> dict[str, dict[str, Any]]:
    """三份各自完整的 PASS 子報告：regression／realhw 容器分片與 rm-topo（每份含自己的量測）。"""
    subj = _fix3_subject(manifest)
    assets = {
        "profiles_source": "bundle:py",
        "profiles_tree_sha256": profiles_sha,
        "default_yaml_sha256": "d" * 64,
        "tools_source": "bundle:py",
    }
    topo_profiles = {
        "profiles_source": "bundle:py",
        "profiles_tree_sha256": profiles_sha,
        "effective_profile_source": "generated:func-test/lib/daemon_harness.py",
        "effective_profile_sha256": "e" * 64,
    }

    def container(shard: str, cid: str) -> dict[str, Any]:
        return {
            "run_id": run_id, "shard": shard, "subject": dict(subj), "assets": dict(assets),
            "candidate_errors": [], "runner_errors": [],
            "observations": [{"id": cid, "status": "PASS", "duration_s": 0.1}],
        }

    return {
        "regression": container("regression", "f1-limits-queryable"),
        "realhw": container("realhw", "p0-doctor"),
        "rm-topo": {
            "run_id": run_id, "shard": "rm-topo", "subject": dict(subj),
            "topology_subjects": {"rm-topo-direct": dict(subj)},
            "topology_profiles": {"rm-topo-direct": dict(topo_profiles)},
            "candidate_errors": [], "runner_errors": [],
            "observations": [{"id": "rm-topo-direct", "status": "PASS", "duration_s": 0.1}],
        },
    }


def _fix3_aggregate(
    tmp_path: Path,
    bundle: Path,
    docs: dict[str, dict[str, Any]],
    *,
    name: str,
    run_id: str = "run-fix3",
    extra_files: dict[str, dict[str, Any]] | None = None,
    case_ids: tuple[str, ...] = ("f1-limits-queryable", "p0-doctor", "rm-topo-direct"),
) -> tuple[int, dict[str, Any]]:
    """把子報告寫成檔案後呼叫正式彙整入口；``docs`` 的鍵決定檔名（分片名稱），內容原樣寫入。"""
    mod = _load_report_mod()
    out_dir = tmp_path / f"out-{name}"
    in_dir = tmp_path / f"in-{name}"
    in_dir.mkdir(parents=True)
    inputs: list[str] = []
    steps = ["build-testpilot=0", "container-regression=0", "container-realhw=0", "build-rm-topo=0", "rm-topo=0"]
    for key, doc in {**docs, **(extra_files or {})}.items():
        fname = "rm-topo-results.json" if key == "rm-topo" else f"container-results-{key}.json"
        path = in_dir / fname
        path.write_text(json.dumps(doc), encoding="utf-8")
        inputs.extend(["--input", str(path)])
    argv = ["aggregate", "--bundle", str(bundle), "--suite", "all", "--out", str(out_dir), "--run-id", run_id]
    for cid in case_ids:
        argv.extend(["--case", cid])
    argv.extend(inputs)
    for st in steps:
        argv.extend(["--step", st])
    rc = mod.main(argv)
    return rc, json.loads((out_dir / "testpilot-report.json").read_text(encoding="utf-8"))


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_5d631ff_1_control_three_complete_shards_pass(tmp_path: Path):
    """對照組：三份各自完整的子報告（含 rm-topo 逐拓樸量測）彙整為 PASS 3/3。"""
    bundle, manifest, sha = _fix3_setup(tmp_path)
    rc, rep = _fix3_aggregate(tmp_path, bundle, _fix3_docs(manifest, sha, "run-fix3"), name="control")
    assert rc == 0 and rep["overall"] == "PASS", rep
    assert rep["summary"]["passed"] == 3, rep


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    "scenario",
    [
        "case_moved_to_wrong_shard_and_realhw_emptied",
        "realhw_without_shard_and_assets",
        "unknown_shard_name",
        "extra_case_from_other_shard",
        "expected_shard_report_absent",
        "same_shard_reported_twice",
    ],
)
def test_v053_5d631ff_1_case_to_shard_list_is_enforced(tmp_path: Path, scenario: str):
    """V053-5d631ff-1：以固定「案例→分片」清單核對；案例放錯分片、分片未宣告／未知、少報告、多報告一律 FAIL。"""
    bundle, manifest, sha = _fix3_setup(tmp_path)
    docs = _fix3_docs(manifest, sha, "run-fix3")
    extra: dict[str, dict[str, Any]] = {}
    expect_text = ""
    if scenario == "case_moved_to_wrong_shard_and_realhw_emptied":
        docs["regression"]["observations"].append(docs["realhw"]["observations"][0])
        docs["realhw"].update({"observations": [], "subject": {}, "assets": {}})
        expect_text = "p0-doctor"
    elif scenario == "realhw_without_shard_and_assets":
        docs["realhw"].pop("shard")
        docs["realhw"].pop("assets")
        expect_text = "realhw"
    elif scenario == "unknown_shard_name":
        docs["realhw"]["shard"] = "realhw-extra"
        expect_text = "realhw-extra"
    elif scenario == "extra_case_from_other_shard":
        docs["realhw"]["observations"].append({"id": "f1-limits-queryable", "status": "PASS", "duration_s": 0.1})
        expect_text = "f1-limits-queryable"
    elif scenario == "expected_shard_report_absent":
        docs.pop("realhw")
        expect_text = "realhw"
    elif scenario == "same_shard_reported_twice":
        extra["realhw-copy"] = json.loads(json.dumps(docs["realhw"]))
        expect_text = "realhw"
    rc, rep = _fix3_aggregate(tmp_path, bundle, docs, name=scenario, extra_files=extra)
    assert rc == 1 and rep["overall"] == "FAIL", f"{scenario} 竟判 PASS：{rep}"
    assert any(expect_text in e for e in rep["integrity_errors"]), rep["integrity_errors"]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    "mutation",
    [
        "no_topology_profiles_map",
        "topology_entry_empty",
        "shipped_profiles_sha_wrong",
        "shipped_profiles_sha_missing",
        "effective_profile_sha_missing",
        "effective_profile_source_missing",
    ],
)
def test_v053_5d631ff_2_rm_topo_requires_per_topology_profiles_evidence(tmp_path: Path, mutation: str):
    """V053-5d631ff-2：每個通過的 rm-topo 拓樸必須各自帶 profiles 量測（候選出貨樹摘要＋實際生效的測試 profile）。"""
    bundle, manifest, sha = _fix3_setup(tmp_path)
    docs = _fix3_docs(manifest, sha, "run-fix3")
    prof = docs["rm-topo"]["topology_profiles"]
    if mutation == "no_topology_profiles_map":
        docs["rm-topo"].pop("topology_profiles")
    elif mutation == "topology_entry_empty":
        prof["rm-topo-direct"] = {}
    elif mutation == "shipped_profiles_sha_wrong":
        prof["rm-topo-direct"]["profiles_tree_sha256"] = "f" * 64
    elif mutation == "shipped_profiles_sha_missing":
        prof["rm-topo-direct"].pop("profiles_tree_sha256")
    elif mutation == "effective_profile_sha_missing":
        prof["rm-topo-direct"].pop("effective_profile_sha256")
    elif mutation == "effective_profile_source_missing":
        prof["rm-topo-direct"].pop("effective_profile_source")
    rc, rep = _fix3_aggregate(tmp_path, bundle, docs, name=mutation)
    assert rc == 1 and rep["overall"] == "FAIL", f"{mutation} 竟判 PASS：{rep}"
    assert any("rm-topo-direct" in e and "profiles" in e for e in rep["integrity_errors"]), rep["integrity_errors"]


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_5d631ff_2_second_topology_without_profiles_fails_even_if_first_has_them(tmp_path: Path):
    """V053-5d631ff-2：同一份 rm-topo 子報告內，第二個 PASS 拓樸缺量測時不得借用第一個拓樸的 profiles 證據。"""
    bundle, manifest, sha = _fix3_setup(tmp_path)
    docs = _fix3_docs(manifest, sha, "run-fix3")
    rm = docs["rm-topo"]
    rm["observations"].append({"id": "rm-topo-nat-host", "status": "PASS", "duration_s": 0.1})
    rm["topology_subjects"]["rm-topo-nat-host"] = _fix3_subject(manifest)
    rc, rep = _fix3_aggregate(
        tmp_path, bundle, docs, name="second-topo",
        case_ids=("f1-limits-queryable", "p0-doctor", "rm-topo-direct", "rm-topo-nat-host"),
    )
    assert rc == 1 and rep["overall"] == "FAIL", rep
    assert any("rm-topo-nat-host" in e and "profiles" in e for e in rep["integrity_errors"]), rep["integrity_errors"]
    assert not any("rm-topo-direct" in e and "profiles" in e for e in rep["integrity_errors"]), rep["integrity_errors"]


def _run_rm_topo_with_fake(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, bundle: Path, notes: dict[str, str], name: str,
) -> dict[str, Any]:
    """以替身拓樸執行正式 ``run_rm_topo.main``；``notes`` 為各拓樸 log 內容（鍵為 direct／nat_host…）。"""
    rm_mod = _load_rm_topo_mod()
    monkeypatch.setattr(
        rm_mod.subprocess, "run",
        lambda argv, *a, **k: subprocess.CompletedProcess(argv, 0, stdout="", stderr=""),
    )

    def fake_topology(ctx, topo: str):
        ctx.note(f"{topo}.log", notes.get(topo, ""))
        return rm_mod.harness.CaseResult("PASS", reason="ok")

    monkeypatch.setattr(rm_mod.remote, "_run_candidate_topology", fake_topology)
    out = tmp_path / f"out-{name}"
    args = ["--bundle", str(bundle), "--out", str(out), "--image-tag", "sw-v053-tp-img",
            "--container-prefix", f"sw-v053-tp-{name[:6]}", "--network-prefix", f"sw-v053-tp-{name[:6]}",
            "--run-id", f"run-{name}"]
    topo_ids = {"direct": "rm-topo-direct", "nat_host": "rm-topo-nat-host"}
    for topo in notes:
        args.extend(["--case", topo_ids[topo]])
    assert rm_mod.main(args) == 0
    return json.loads((out / "rm-topo-results.json").read_text(encoding="utf-8"))


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_5d631ff_2_run_rm_topo_measures_profiles_per_topology(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """V053-5d631ff-2：run_rm_topo 各拓樸自己的 log 量到 profiles 才算；PASS 卻量不到、或出貨摘要與 manifest 不符都要寫進錯誤。"""
    bundle, manifest, sha = _fix3_setup(tmp_path)
    subj = _fix3_subject(manifest)
    good = {
        "profiles_source": "bundle:py", "profiles_tree_sha256": sha,
        "effective_profile_source": "generated:func-test/lib/daemon_harness.py",
        "effective_profile_sha256": "e" * 64,
    }
    bad = dict(good, profiles_tree_sha256="f" * 64)

    def log(profiles: dict[str, Any] | None) -> str:
        text = f"[serialwrap]   候選核對量測：{json.dumps(subj, sort_keys=True)}\n"
        if profiles is not None:
            text += f"[serialwrap]   候選 profiles 量測：{json.dumps(profiles, sort_keys=True)}\n"
        return text

    doc = _run_rm_topo_with_fake(
        tmp_path, monkeypatch, bundle, {"direct": log(good), "nat_host": log(None)}, "own",
    )
    assert doc["topology_profiles"]["rm-topo-direct"] == good, doc
    assert doc["topology_profiles"]["rm-topo-nat-host"] == {}, doc
    errs = doc["candidate_errors"]
    assert any("rm-topo-nat-host" in e and "profiles" in e for e in errs), errs
    assert not any("rm-topo-direct" in e and "profiles" in e for e in errs), errs

    doc2 = _run_rm_topo_with_fake(tmp_path, monkeypatch, bundle, {"direct": log(bad)}, "mismatch")
    assert any("rm-topo-direct" in e and "profiles" in e for e in doc2["candidate_errors"]), doc2


def _fix3_python_copy_bundle(root: Path) -> tuple[Path, dict[str, Any], str]:
    """宣告為「Python 直譯器複本」模式（runtime 雜湊不是固定啟動檔）的候選包；回傳 (bundle, manifest, 複本 SHA)。"""
    bundle, manifest = _make_python_launcher_bundle(root, version="0.5.2")
    runtime = bundle / "py" / "bin" / "python3"
    runtime.write_bytes("#!/bin/sh\n# 直譯器複本（非固定啟動檔）\n".encode("utf-8"))
    runtime.chmod(0o755)
    copy_sha = hashlib.sha256(runtime.read_bytes()).hexdigest()
    manifest["components"]["daemon"]["runtime"]["sha256"] = copy_sha
    (bundle / "release-manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    return bundle, manifest, copy_sha


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize(
    "mutation, expect_error",
    [
        ("correct_copy_subject", False),
        ("wrong_image_but_candidate_runtime_field", True),
        ("correct_image_but_extra_runtime_field", True),
    ],
)
def test_v053_5d631ff_3_copy_mode_is_decided_by_candidate_manifest(
    tmp_path: Path, mutation: str, expect_error: bool
):
    """V053-5d631ff-3：比對欄位由受測 bundle 的 manifest 決定；子報告多帶 runtime_sha256 不得改變判準（模式不符就是錯）。"""
    mod = _load_report_mod()
    bundle, manifest, copy_sha = _fix3_python_copy_bundle(tmp_path / "copy-bundle")
    daemon = manifest["components"]["daemon"]
    subject = {
        "implementation": "python", "version": "0.5.2", "code_fingerprint": daemon["code_fingerprint"],
        "image_sha256": copy_sha, "cli_sha256": manifest["components"]["cli"]["sha256"],
    }
    if mutation == "wrong_image_but_candidate_runtime_field":
        subject["image_sha256"] = "1" * 64
        subject["runtime_sha256"] = copy_sha
    elif mutation == "correct_image_but_extra_runtime_field":
        subject["runtime_sha256"] = copy_sha
    errors = mod.verify_live_subject(subject, bundle, require_cli_sha=True)
    assert bool(errors) is expect_error, errors


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_5d631ff_3_launcher_mode_requires_runtime_sha_field(tmp_path: Path):
    """V053-5d631ff-3：候選為固定啟動檔時，受測身分必須帶 runtime_sha256；少了就是模式不符。"""
    mod = _load_report_mod()
    bundle, manifest = _make_python_launcher_bundle(tmp_path / "launcher-bundle", version="0.5.2")
    daemon = manifest["components"]["daemon"]
    launcher_sha = daemon["runtime"]["sha256"]
    subject = {
        "implementation": "python", "version": "0.5.2", "code_fingerprint": daemon["code_fingerprint"],
        "image_sha256": launcher_sha, "cli_sha256": manifest["components"]["cli"]["sha256"],
    }
    errors = mod.verify_live_subject(subject, bundle, require_cli_sha=True)
    assert any("runtime_sha256" in e for e in errors), errors
    assert mod.verify_live_subject({**subject, "runtime_sha256": launcher_sha}, bundle, require_cli_sha=True) == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_5d631ff_3_aggregate_rejects_child_report_that_switches_mode(tmp_path: Path):
    """V053-5d631ff-3：彙整入口對 Python 複本候選，拒收自行改成啟動檔模式（錯映像＋正確 runtime 欄位）的子報告。"""
    bundle, manifest, copy_sha = _fix3_python_copy_bundle(tmp_path / "copy-bundle")
    from sw_core import release_manifest as sw_manifest  # noqa: PLC0415

    shipped = bundle / "py" / "sw_core" / "assets" / "profiles"
    shipped.mkdir(parents=True)
    (shipped / "default.yaml").write_text("defaults: {}\nprofiles: {}\n", encoding="utf-8")
    profiles_sha = sw_manifest.tree_sha256(str(shipped))
    manifest["components"]["assets"] = {"profiles_sha256": profiles_sha}
    (bundle / "release-manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    daemon = manifest["components"]["daemon"]
    good = {
        "implementation": "python", "version": "0.5.2", "code_fingerprint": daemon["code_fingerprint"],
        "image_sha256": copy_sha, "cli_sha256": manifest["components"]["cli"]["sha256"],
    }
    switched = dict(good, image_sha256="1" * 64, runtime_sha256=copy_sha)
    prof = {
        "profiles_source": "bundle:py", "profiles_tree_sha256": profiles_sha,
        "effective_profile_source": "generated:func-test/lib/daemon_harness.py", "effective_profile_sha256": "e" * 64,
    }
    results: dict[str, int] = {}
    for name, subj in (("good", good), ("switched", switched)):
        doc = {
            "run_id": "run-mode", "shard": "rm-topo", "subject": dict(subj),
            "topology_subjects": {"rm-topo-direct": dict(subj)}, "topology_profiles": {"rm-topo-direct": prof},
            "candidate_errors": [], "runner_errors": [],
            "observations": [{"id": "rm-topo-direct", "status": "PASS", "duration_s": 0.1}],
        }
        in_file = tmp_path / f"rm-topo-results-{name}.json"
        in_file.write_text(json.dumps(doc), encoding="utf-8")
        results[name] = _load_report_mod().main([
            "aggregate", "--bundle", str(bundle), "--suite", "rm-topo", "--case", "rm-topo-direct",
            "--input", str(in_file), "--out", str(tmp_path / f"out-{name}"), "--run-id", "run-mode",
            "--step", "build-rm-topo=0", "--step", "rm-topo=0",
        ])
    assert results == {"good": 0, "switched": 1}, results


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_5d631ff_6_pane_holder_scan_sees_real_fd_holder_in_tree_only(tmp_path):
    """V053-5d631ff-6：真實 /proc 掃描：只回報 pane 行程樹內確實開啟該裝置的 PID，不含樹外的旁觀持有者。"""
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    from realhw.cases import p1_handoff  # noqa: PLC0415

    dev = tmp_path / "fake-tty"
    dev.write_text("", encoding="utf-8")
    code = "import sys,time; f=open(sys.argv[1]); print('opened', flush=True); time.sleep(30)"
    in_tree = subprocess.Popen([sys.executable, "-c", code, str(dev)], stdout=subprocess.PIPE, text=True)
    bystander = subprocess.Popen([sys.executable, "-c", code, str(dev)], stdout=subprocess.PIPE, text=True)
    try:
        assert in_tree.stdout.readline().strip() == "opened"
        assert bystander.stdout.readline().strip() == "opened"
        real_dev = os.path.realpath(dev)
        assert p1_handoff._pane_holder_pids(in_tree.pid, real_dev) == {in_tree.pid}
        assert bystander.pid not in p1_handoff._pane_holder_pids(in_tree.pid, real_dev)
        assert p1_handoff._pane_holder_pids(in_tree.pid, real_dev + "-other") == set()
    finally:
        for proc in (in_tree, bystander):
            proc.kill()
            proc.wait(timeout=5)


# ---------------------------------------------------------------- 10. 第四輪（V053-87074e6-1：候選漏 profiles_sha256 在每個入口都 FAIL）


def _fix4_bundle_with_profiles(tmp_path: Path, *, declare: str | None = "tree") -> tuple[Path, str]:
    """候選包帶真實出貨 profiles 樹；``declare``：``tree``＝宣告正確摘要、``None``＝漏欄、其他字串＝原樣宣告。"""
    from sw_core import release_manifest as sw_manifest  # noqa: PLC0415

    bundle, manifest = _make_bundle(tmp_path / "bundle", version="0.5.2")
    manifest["components"].pop("assets", None)
    shipped = bundle / "py" / "sw_core" / "assets" / "profiles"
    shipped.mkdir(parents=True)
    (shipped / "default.yaml").write_text("defaults: {}\nprofiles: {}\n", encoding="utf-8")
    tree_sha = sw_manifest.tree_sha256(str(shipped))
    if declare == "tree":
        manifest["components"]["assets"] = {"profiles_sha256": tree_sha}
    elif declare is not None:
        manifest["components"]["assets"] = {"profiles_sha256": declare}
    (bundle / "release-manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    return bundle, tree_sha


_FIX4_BAD_DECLARATIONS = [None, "", "A" * 64, "a" * 63, "a" * 65, "g" * 64, 12345]


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("declared", _FIX4_BAD_DECLARATIONS)
def test_v053_87074e6_1_verify_bundle_rejects_missing_or_malformed_profiles_sha256(tmp_path: Path, declared):
    mod = _load_report_mod()
    bundle, _tree = _fix4_bundle_with_profiles(tmp_path, declare=None)
    manifest = json.loads((bundle / "release-manifest.json").read_text(encoding="utf-8"))
    if declared is not None:
        manifest["components"]["assets"] = {"profiles_sha256": declared}
    (bundle / "release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    with pytest.raises(ValueError, match="profiles_sha256"):
        mod.verify_bundle_dir(bundle)
    assert mod.main(["verify-bundle", "--bundle", str(bundle)]) == 2


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_87074e6_1_verify_bundle_accepts_64_hex_declaration(tmp_path: Path):
    mod = _load_report_mod()
    bundle, tree = _fix4_bundle_with_profiles(tmp_path)
    assert mod.verify_bundle_dir(bundle)["profiles_sha256"] == tree


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("declared", _FIX4_BAD_DECLARATIONS)
def test_v053_87074e6_1_measure_profiles_alone_rejects_missing_declaration(tmp_path: Path, declared, monkeypatch, capsys):
    """`measure-profiles` 單獨執行：量測本身完整（出貨樹、生效 profile 清單都在），只有候選漏欄也要拒絕。"""
    mod = _load_report_mod()
    bundle, _tree = _fix4_bundle_with_profiles(tmp_path, declare=None)
    manifest = json.loads((bundle / "release-manifest.json").read_text(encoding="utf-8"))
    if declared is not None:
        manifest["components"]["assets"] = {"profiles_sha256": declared}
    (bundle / "release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    listing = f"{'b' * 64}  func-test.yaml\n"
    with pytest.raises(ValueError, match="profiles_sha256"):
        mod.measure_topology_profiles(bundle, listing)
    monkeypatch.setattr(sys, "stdin", __import__("io").StringIO(listing))
    assert mod.main(["measure-profiles", "--bundle", str(bundle)]) == 2
    assert "profiles_sha256" in capsys.readouterr().err
    # 對照：宣告正確時同樣的量測成功
    good_bundle, tree = _fix4_bundle_with_profiles(tmp_path / "good")
    assert mod.measure_topology_profiles(good_bundle, listing)["profiles_tree_sha256"] == tree


@pytest.mark.core_portable
@pytest.mark.memory_only
@pytest.mark.parametrize("expected", ["", "A" * 64, "short"])
def test_v053_87074e6_1_topology_verification_fails_on_empty_expected(expected: str):
    """核對時預期值為空（或格式不符）一律 FAIL，即使量測本身完整。"""
    mod = _load_report_mod()
    measured = {
        "profiles_source": "bundle:py", "profiles_tree_sha256": "c" * 64,
        "effective_profile_source": "generated:func-test/lib/daemon_harness.py",
        "effective_profile_sha256": "e" * 64,
    }
    assert mod.verify_topology_profiles(measured, "c" * 64) == []
    errs = mod.verify_topology_profiles(measured, expected)
    assert errs and any("profiles_sha256" in e for e in errs), errs


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_87074e6_1_aggregate_fails_when_candidate_omits_profiles_sha256_but_measurements_complete(tmp_path: Path):
    """量測完整、只有候選漏欄：正式彙整入口與 load_sub_reports 都必須 FAIL，不得全過。"""
    mod = _load_report_mod()
    bundle, manifest, sha = _fix3_setup(tmp_path)
    # 對照組：候選宣告正常 → PASS
    rc_ok, rep_ok = _fix3_aggregate(tmp_path, bundle, _fix3_docs(manifest, sha, "run-fix3"), name="ok")
    assert rc_ok == 0 and rep_ok["overall"] == "PASS", rep_ok
    # 漏欄：移除 assets
    manifest["components"].pop("assets")
    (bundle / "release-manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    omit_docs = _fix3_docs(manifest, sha, "run-fix3")
    try:
        rc, rep = _fix3_aggregate(tmp_path, bundle, omit_docs, name="omit")
    except FileNotFoundError:  # 入口在候選核對就拒絕、沒有產生報告，也是 FAIL
        rc, rep = 2, {}
    assert rc != 0, "候選漏 profiles_sha256 卻判 PASS"
    assert rep.get("overall") != "PASS", rep
    # 直接以「候選資訊缺欄」呼叫 load_sub_reports：每個分片與拓樸都要有錯
    docs = _fix3_docs(manifest, sha, "run-fix3")
    in_dir = tmp_path / "direct-in"
    in_dir.mkdir()
    paths = []
    for key, doc in docs.items():
        fname = "rm-topo-results.json" if key == "rm-topo" else f"container-results-{key}.json"
        (in_dir / fname).write_text(json.dumps(doc), encoding="utf-8")
        paths.append(in_dir / fname)
    scope = mod.select_catalog_scope(mod.discover_case_catalog(), suite="all", requested_cases=["f1-limits-queryable", "p0-doctor", "rm-topo-direct"])
    cand = {"implementation": "rust", "runtime_sha256": "", "profiles_sha256": ""}
    _o, _s, _a, errors = mod.load_sub_reports(paths, run_id="run-fix3", scope=scope, bundle_dir=bundle, candidate=cand)
    assert any("profiles_sha256" in e for e in errors), errors


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_87074e6_1_container_runner_flags_missing_declaration(tmp_path: Path):
    runner = _load_container_runner_mod()
    bundle, _tree = _fix4_bundle_with_profiles(tmp_path, declare=None)
    _yaml, _meta, errs = runner._resolve_bundle_profiles(bundle)
    assert any("profiles_sha256" in e for e in errs), errs
    good, _ = _fix4_bundle_with_profiles(tmp_path / "good")
    assert runner._resolve_bundle_profiles(good)[2] == []


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_87074e6_1_run_rm_topo_refuses_candidate_without_declaration(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """run_rm_topo 入口：漏欄的候選不得跑出 PASS 子報告（量測完整也不行）。"""
    rm_mod = _load_rm_topo_mod()
    bundle, _tree = _fix4_bundle_with_profiles(tmp_path, declare=None)
    called: list[str] = []
    monkeypatch.setattr(rm_mod.remote, "_run_candidate_topology", lambda ctx, topo: called.append(topo))
    out = tmp_path / "out"
    rc = rm_mod.main(["--bundle", str(bundle), "--out", str(out), "--image-tag", "sw-v053-tp-img",
                      "--container-prefix", "sw-v053-tp-x", "--network-prefix", "sw-v053-tp-x",
                      "--run-id", "run-omit", "--case", "rm-topo-direct"])
    assert rc != 0 and called == []
    doc_path = out / "rm-topo-results.json"
    if doc_path.exists():
        doc = json.loads(doc_path.read_text(encoding="utf-8"))
        assert doc["candidate_errors"] or doc["runner_errors"], doc
        assert all(o["status"] != "PASS" for o in doc["observations"]), doc


@pytest.mark.core_portable
@pytest.mark.memory_only
def test_v053_87074e6_7_11_entry_script_uses_least_privilege_out_dir_and_has_no_unused_plan_json():
    """V053-767220f-7／11：輸出目錄不再 chmod 0777；沒有人讀的 plan.json 不再寫出。"""
    text = RUN_TESTPILOT.read_text(encoding="utf-8")
    assert "0777" not in text, "輸出目錄不得放寬為全域可寫"
    assert "plan.json" not in text, "plan.json 沒有任何讀者，不得再寫出"


def _acl_env(tmp_path: Path, *, setfacl_ok: bool, py_hook: bool) -> tuple[dict[str, str], Path, Path]:
    """假 ``id -u``＝1001、假 ``setfacl``（記錄呼叫並依參數成功或失敗）、假 docker；回傳 (env, setfacl 記錄, rm-topo 記錄)。"""
    fake_bin = tmp_path / "acl-bin"
    fake_bin.mkdir()
    real_id = shutil.which("id") or "/usr/bin/id"
    (fake_bin / "id").write_text(
        f'#!/bin/sh\nif [ "$1" = "-u" ]; then echo 1001; exit 0; fi\nexec {real_id} "$@"\n', encoding="utf-8")
    acl_log = tmp_path / "setfacl.log"
    rt_log = tmp_path / "rm-topo-invoked.log"
    (fake_bin / "setfacl").write_text(
        f'#!/bin/sh\necho "$@" >> {shlex.quote(str(acl_log))}\nexit {0 if setfacl_ok else 1}\n', encoding="utf-8")
    (fake_bin / "docker").write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    if py_hook:
        (fake_bin / "python3").write_text(
            f"""#!{sys.executable}
import os, sys
args = sys.argv[1:]
if len(args) >= 2 and args[0] == "-m" and args[1] == "scripts.docker.run_rm_topo":
    open({str(rt_log)!r}, "a").write("invoked\\n")
    sys.exit(0)
os.execv({sys.executable!r}, [{sys.executable!r}, *args])
""", encoding="utf-8")
    for p in fake_bin.iterdir():
        p.chmod(0o755)
    tmpdir = tmp_path / "tmpdir"
    tmpdir.mkdir()
    return {"PATH": f"{fake_bin}:{os.environ.get('PATH', '')}", "TMPDIR": str(tmpdir)}, acl_log, rt_log


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_3d2ea9a_2_rm_topo_only_does_not_require_container_acl(tmp_path: Path):
    """V053-3d2ea9a-2：只跑 rm-topo 時沒有容器寫 /out，非 UID 1000 也不得因 setfacl 失敗而拒跑；新目錄為 0700。"""
    bundle, _manifest = _make_bundle(tmp_path / "bundle", version="0.5.2")
    out = tmp_path / "out"
    env, acl_log, rt_log = _acl_env(tmp_path, setfacl_ok=False, py_hook=True)
    old = os.umask(0)  # 呼叫者 umask 000 也不得讓新目錄開放給其他人
    try:
        r = _run_sh("--bundle", str(bundle), "--suite", "rm-topo", "--case", "rm-topo-direct",
                    "--out", str(out), env=env)
    finally:
        os.umask(old)
    assert "無法讓容器內 UID 1000" not in r.stderr, _tail(r)
    assert rt_log.exists(), "rm-topo 步驟應已啟動\n" + _tail(r)
    assert not acl_log.exists(), "純 rm-topo 不需要容器寫入權，不得呼叫 setfacl"
    assert (out.stat().st_mode & 0o777) == 0o700, oct(out.stat().st_mode)


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_3d2ea9a_2_container_suite_still_refuses_when_acl_unavailable(tmp_path: Path):
    """容器分片需要 UID 1000 寫入權：非 UID 1000 且 setfacl 失敗 → exit 3，且不進入 build／分片。"""
    bundle, _manifest = _make_bundle(tmp_path / "bundle", version="0.5.2")
    out = tmp_path / "out"
    env, acl_log, _rt_log = _acl_env(tmp_path, setfacl_ok=False, py_hook=False)
    r = _run_sh("--bundle", str(bundle), "--suite", "regression", "--case", "f1-limits-queryable",
                "--out", str(out), env=env)
    assert r.returncode == 3, _tail(r)
    assert "無法讓容器內 UID 1000" in r.stderr, _tail(r)
    assert acl_log.exists()
    assert "建置假板驗證映像" not in r.stdout, _tail(r)


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_3d2ea9a_2_container_suite_new_out_dir_is_0700_then_acl_for_uid_1000_only(tmp_path: Path):
    """容器分片：新目錄從 0700 建立（umask 000 也一樣），先清掉繼承的 ACL，再只對 UID 1000 加一筆。"""
    bundle, _manifest = _make_bundle(tmp_path / "bundle", version="0.5.2")
    out = tmp_path / "out"
    env, acl_log, _rt_log = _acl_env(tmp_path, setfacl_ok=True, py_hook=False)
    old = os.umask(0)
    try:
        _run_sh("--bundle", str(bundle), "--suite", "regression", "--case", "f1-limits-queryable",
                "--out", str(out), env=env)
    finally:
        os.umask(old)
    assert (out.stat().st_mode & 0o777) == 0o700, oct(out.stat().st_mode)
    calls = acl_log.read_text(encoding="utf-8").splitlines()
    assert calls == [f"-b -k {out}", f"-m u:1000:rwx {out}"], calls


@pytest.mark.posix_only
@pytest.mark.process_rpc
def test_v053_de417cc_container_suite_existing_out_dir_keeps_its_acl(tmp_path: Path):
    """既有輸出目錄是使用者的：不清 ACL、不改權限，只加 UID 1000 一筆。"""
    bundle, _manifest = _make_bundle(tmp_path / "bundle", version="0.5.2")
    out = tmp_path / "out"
    out.mkdir()
    out.chmod(0o750)
    env, acl_log, _rt_log = _acl_env(tmp_path, setfacl_ok=True, py_hook=False)
    _run_sh("--bundle", str(bundle), "--suite", "regression", "--case", "f1-limits-queryable",
            "--out", str(out), env=env)
    assert (out.stat().st_mode & 0o777) == 0o750, oct(out.stat().st_mode)
    assert acl_log.read_text(encoding="utf-8").splitlines() == [f"-m u:1000:rwx {out}"]
