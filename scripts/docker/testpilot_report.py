"""容器假板 TestPilot 候選核對（C8）與逐支結果彙整（純邏輯，可單測）。

契約要點（v0.5.3 裁決「TestPilot 與實機案例（A6）」）：
- 動態自 ``serialwrap_regression`` 與 ``serialwrap_reliability`` 兩個 registry 盤點全部案例
  （絕不硬編碼案例總數或清單，案例增減時彙整自動跟隨）。
- 每個案例在彙整表恰好出現一列：漏跑、重複、未知案例一律令 ``overall = "FAIL"``。
- 執行中 ``SKIP`` 視為未通過（``overall = "FAIL"``），絕不得改寫成 ``ENV_UNSUPPORTED``。
- 只有 ``PASS`` 與具名理由的 ``ENV_UNSUPPORTED``（且 ``passed > 0``、零缺漏／重複／未知、
  零子步驟非 0 結束碼、子報告 run_id 全數相符、且 C8 候選核對通過）才算 ``overall = "PASS"``。
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any, Mapping, Sequence

REPO_ROOT = Path(__file__).resolve().parents[2]
for _p in (str(REPO_ROOT / "regression"), str(REPO_ROOT / "reliability"), str(REPO_ROOT)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

VALID_SUITES = frozenset({"regression", "realhw", "rm-topo", "all"})
VALID_STATUSES = frozenset({"PASS", "FAIL", "SKIP", "ENV_UNSUPPORTED"})

# 容器環境先天無法滿足、須真實硬體／主機環境的案例清單（reason_code, 說明）。
# 執行中才發生的 SKIP 絕不列在此表，維持 SKIP 並令整場 FAIL。
CONTAINER_UNSUPPORTED_REASONS: dict[str, tuple[str, str]] = {
    "f4-usb-fast-reattach": (
        "env_unsupported:windows_com0com",
        "環境不支援：需要 Windows com0com COM20:COM21 虛擬序列埠與擁有者控制工具",
    ),
    "f5-deferred-dropped-after-reboot": (
        "env_unsupported:container_no_real_reboot",
        "環境不支援：需要實板重開（容器內 /proc/sys/kernel/random/boot_id 不變，C4 禁止假造重開證明）",
    ),
    "f8-legacy-attached-upgrade": (
        "env_unsupported:legacy_systemd_upgrade",
        "環境不支援：需要預先安裝 0.3.x 舊版 daemon 與真實 systemd --user／(sd-pam) 環境",
    ),
    "f9-reboot-autoboot-unmolested": (
        "env_unsupported:container_no_real_reboot",
        "環境不支援：需要實板重開與 U-Boot autoboot 流程（容器內 boot_id 不變，C4）",
    ),
    "f9-quiet-window-agent-passthrough": (
        "env_unsupported:container_no_real_reboot",
        "環境不支援：需要實板重開證明（容器內 boot_id 不變，C4）",
    ),
    "f9-reboot-stale-ready": (
        "env_unsupported:container_no_real_reboot",
        "環境不支援：需要實板重開與延遲開機 banner（容器內 boot_id 不變，C4）",
    ),
    "f9-attach-during-boot-reprobes": (
        "env_unsupported:container_no_real_reboot",
        "環境不支援：需要實板重開開機窗（容器內 boot_id 不變，C4）",
    ),
    "f9-uboot-readonly-and-console-kept": (
        "env_unsupported:container_no_uboot",
        "環境不支援：需要實板重開與 U-Boot 互動提示符（容器內 boot_id 不變，C4）",
    ),
    "f9-spontaneous-reboot-agent-gated": (
        "env_unsupported:container_no_real_reboot",
        "環境不支援：需要實板自發重開證明（容器內 boot_id 不變，C4）",
    ),
    "f9-expect-reboot-chained": (
        "env_unsupported:container_no_real_reboot",
        "環境不支援：需要實板串接重開證明（容器內 boot_id 不變，C4）",
    ),
    "f9-brcm-spaced-prompt-reboot-login": (
        "env_unsupported:container_no_real_reboot",
        "環境不支援：需要 BRCM 實板重開證明（容器內 boot_id 不變，C4）",
    ),
    "f9-uboot-interrupt-not-ready": (
        "env_unsupported:container_no_uboot",
        "環境不支援：需要實板重開並中斷 autoboot 停在 U-Boot（容器內 boot_id 不變，C4）",
    ),
    "f9-reboot-boot-interrupt-lease": (
        "env_unsupported:container_no_uboot",
        "環境不支援：需要實板重開並在倒數窗內中斷 autoboot（容器內 boot_id 不變，C4）",
    ),
    "f10-share-two-nat-same-screen": (
        "env_unsupported:share_bench",
        "環境不支援：分享端只在原生 Windows 執行，另需要另一個 NAT 後面的受邀端",
    ),
    "f10-share-tera-term-opens-url": (
        "env_unsupported:share_bench",
        "環境不支援：分享端只在原生 Windows 執行，另需要Tera Term 5 桌面",
    ),
    "f10-share-never-opens-other-com": (
        "env_unsupported:share_bench",
        "環境不支援：分享端只在原生 Windows 執行，另需要第二個實體 COM 與 OS 開檔追蹤",
    ),
    "f10-share-busy-holder-and-takeover": (
        "env_unsupported:share_bench",
        "環境不支援：分享端只在原生 Windows 執行，另需要Tera Term 5 桌面與另一個使用者",
    ),
    "f10-share-restores-after-any-ending": (
        "env_unsupported:share_bench",
        "環境不支援：分享端只在原生 Windows 執行，另需要可重開的乾淨 Windows VM",
    ),
    "p1-rst-reboot": (
        "env_unsupported:container_no_real_reboot",
        "環境不支援：需要實板重開證明（容器內 boot_id 不變，C4）",
    ),
    "p1-rst-bootwindow": (
        "env_unsupported:container_no_real_reboot",
        "環境不支援：需要實板重開開機窗（容器內 boot_id 不變，C4）",
    ),
    "p1-hp-cycle": (
        "env_unsupported:usbipd",
        "環境不支援：需要實體 USB-UART 與 usbipd 熱插拔能力",
    ),
    "p1-hp-reorder": (
        "env_unsupported:usbipd",
        "環境不支援：需要兩塊實體 USB-UART 與 usbipd 熱插拔重排能力",
    ),
    "rm-live-e2e": (
        "env_unsupported:docker",
        "環境不支援：測試容器採 --network none 且不掛載 docker.sock，無法自容器內啟動對端 sshd 容器",
    ),
    "rm-live-orphan": (
        "env_unsupported:docker",
        "環境不支援：測試容器採 --network none 且不掛載 docker.sock，無法自容器內啟動對端 sshd 容器",
    ),
    "rm-live-cycle": (
        "env_unsupported:docker",
        "環境不支援：測試容器採 --network none 且不掛載 docker.sock，無法自容器內啟動對端 sshd 容器",
    ),
}


# 單一容器啟動上限 20 分鐘：全量 regression＋realhw 放在同一個容器會超過，因此依案例屬性分片，
# 每片各自起一個全新容器（全新假板與 daemon）。1MB 傳檔（f7-larger-file-not-truncated）、其餘 F7
# 與 F11 洪水受 115200 線速限制最耗時，各自獨立分片，避免任一容器觸及 20 分鐘上限。
SHARD_ORDER: tuple[str, ...] = (
    "regression",
    "regression-f7",
    "regression-f7-large",
    "regression-f11",
    "realhw",
)

_STALE_EXACT_NAMES = frozenset({
    "testpilot-report.json",
    "testpilot-report.md",
    "container-results.json",
    "rm-topo-results.json",
})


def shard_of(item: Mapping[str, Any]) -> str | None:
    """回傳案例所屬的容器分片名稱；rm-topo 在主機端執行，不屬於任何容器分片。"""
    suite = str(item.get("suite") or "")
    cid = str(item.get("id") or "")
    if suite == "regression":
        family = str(item.get("group") or "").upper()
        if cid == "f7-larger-file-not-truncated":
            return "regression-f7-large"
        if family == "F7":
            return "regression-f7"
        if family == "F11":
            return "regression-f11"
        return "regression"
    if suite == "realhw":
        return "realhw"
    return None


RM_TOPO_SHARD = "rm-topo"


def report_shard_of(item: Mapping[str, Any]) -> str | None:
    """案例在彙整端所屬的「子報告分片」：容器分片，或在主機端執行的 ``rm-topo``。"""
    name = shard_of(item)
    if name is not None:
        return name
    if str(item.get("suite") or "") == "rm-topo":
        return RM_TOPO_SHARD
    return None


def expected_shard_cases(scope: Sequence[Mapping[str, Any]]) -> dict[str, list[str]]:
    """固定的「分片 → 案例 ID」清單（V053-5d631ff-1）；彙整端以它核對各子報告，不採信子報告自述。"""
    out: dict[str, list[str]] = {}
    for item in scope:
        name = report_shard_of(item)
        if name is None:
            continue
        out.setdefault(name, []).append(str(item["id"]))
    return out


def plan_shards(scope: Sequence[Mapping[str, Any]]) -> list[dict[str, Any]]:
    """把本次範圍切成容器分片；每支容器案例恰好落在一片，空的分片不列。"""
    buckets: dict[str, list[str]] = {name: [] for name in SHARD_ORDER}
    for item in scope:
        name = shard_of(item)
        if name is None:
            continue
        buckets[name].append(str(item["id"]))
    return [{"name": name, "ids": ids} for name, ids in buckets.items() if ids]


def find_stale_report_files(out_dir: Path) -> list[str]:
    """檢查輸出目錄是否已存在任何舊報表或舊子報告（V053-767220f-3）。"""
    if not out_dir.exists():
        return []
    if not out_dir.is_dir():
        return [out_dir.name]
    found: list[str] = []
    for entry in sorted(out_dir.iterdir(), key=lambda p: p.name):
        name = entry.name
        if name in _STALE_EXACT_NAMES or (name.startswith("container-results-") and name.endswith(".json")):
            found.append(name)
    return found


def detect_repo_commit(repo_root: Path = REPO_ROOT) -> str:
    """讀取測試台所在 repo 的 HEAD commit（唯讀），無法取得時回傳 'unknown'。"""
    try:
        cp = subprocess.run(
            ["git", "-C", str(repo_root), "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
        if cp.returncode == 0 and cp.stdout.strip():
            return cp.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        pass
    return "unknown"


def _file_sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


_SHA256_HEX = re.compile(r"[0-9a-f]{64}")


def is_sha256_hex(value: Any) -> bool:
    """64 碼小寫十六進位字串（V053-87074e6-1：候選的 profiles 摘要不得缺漏或格式不符）。"""
    return isinstance(value, str) and _SHA256_HEX.fullmatch(value) is not None


def declared_profiles_sha256(manifest: Any) -> Any:
    assets = ((manifest.get("components") or {}).get("assets")) if isinstance(manifest, Mapping) else None
    return assets.get("profiles_sha256") if isinstance(assets, Mapping) else None


PROFILES_SHA_MISSING_MSG = (
    "候選 release-manifest.json 缺少或格式不符的 components.assets.profiles_sha256（須為 64 碼小寫十六進位）"
)


def verify_bundle_dir(bundle_dir: Path) -> dict[str, Any]:
    """C8 進場核對：確認候選目錄含有效 release-manifest.json，且 CLI／daemon 執行檔與摘要逐項相符。"""
    root = Path(bundle_dir).expanduser().resolve()
    if not root.is_dir():
        raise ValueError(f"bundle 目錄不存在：{root}")
    manifest_path = root / "release-manifest.json"
    if not manifest_path.is_file():
        raise ValueError(f"bundle 缺少 release-manifest.json：{root}")
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise ValueError(f"release-manifest.json 無法解析：{exc}") from None
    if not isinstance(manifest, dict):
        raise ValueError("release-manifest.json 頂層必須是 JSON object")

    try:
        components = manifest["components"]
        cli_meta = components["cli"]
        daemon_meta = components["daemon"]
        cli_rel = str(cli_meta["path"])
        cli_expected_sha = str(cli_meta["sha256"])
        launcher = daemon_meta["launcher"]
        daemon_rel = str(launcher["path"])
        daemon_expected_sha = str(launcher["sha256"])
        impl = str(daemon_meta.get("implementation") or "")
        version = str(daemon_meta.get("version") or manifest.get("bundle_version") or "")
        fp = str(daemon_meta.get("code_fingerprint") or (daemon_expected_sha[:12] if impl == "rust" else ""))
        git_rev = str(manifest.get("git_revision") or daemon_meta.get("git_revision") or "")
    except (KeyError, TypeError, AttributeError) as exc:
        raise ValueError(f"release-manifest.json 欄位缺漏：{exc}") from None

    if impl not in ("rust", "python"):
        raise ValueError(f"release-manifest.json daemon implementation 無效：{impl!r}")
    if not version:
        raise ValueError("release-manifest.json 缺少版本號")

    checks: list[tuple[str, str, str]] = [
        ("cli", cli_rel, cli_expected_sha),
        ("daemon", daemon_rel, daemon_expected_sha),
    ]
    runtime_meta = daemon_meta.get("runtime") if isinstance(daemon_meta.get("runtime"), Mapping) else None
    runtime_rel = ""
    runtime_expected_sha = ""
    if impl == "python":
        if not runtime_meta or not runtime_meta.get("path") or not runtime_meta.get("sha256"):
            raise ValueError("Python 候選包 release-manifest.json 缺少 components.daemon.runtime 路徑或雜湊")
        runtime_rel = str(runtime_meta["path"])
        runtime_expected_sha = str(runtime_meta["sha256"])
        checks.append(("runtime", runtime_rel, runtime_expected_sha))

    for label, rel, expected_sha in checks:
        target = (root / rel).resolve()
        if not target.is_relative_to(root):
            raise ValueError(f"bundle {label} 路徑越界：{rel}")
        if not target.is_file() or not os.access(target, os.X_OK):
            raise ValueError(f"bundle 缺少可執行 {label}：{target}")
        actual_sha = _file_sha256(target)
        if actual_sha != expected_sha:
            raise ValueError(
                f"bundle {label} SHA-256 摘要不符（manifest={expected_sha}，實際={actual_sha}）"
            )

    profiles_declared = declared_profiles_sha256(manifest)
    if not is_sha256_hex(profiles_declared):
        raise ValueError(PROFILES_SHA_MISSING_MSG)
    return {
        "bundle_dir": str(root),
        "implementation": impl,
        "version": version,
        "git_revision": git_rev,
        "code_fingerprint": fp,
        "cli_path": cli_rel,
        "cli_sha256": cli_expected_sha,
        "daemon_path": daemon_rel,
        "daemon_sha256": daemon_expected_sha,
        "runtime_path": runtime_rel,
        "runtime_sha256": runtime_expected_sha,
        "manifest_sha256": _file_sha256(manifest_path),
        "profiles_sha256": str(profiles_declared),
    }


def check_path_only_bundle_binaries(bundle_dir: Path, *, env_path: str | None = None) -> list[str]:
    """C8 防繞過：掃描 PATH 上全部目錄，若出現不屬於候選 bundle/bin 的 serialwrap／serialwrapd 一律拒跑。"""
    bundle_bin = (Path(bundle_dir).resolve() / "bin").resolve()
    raw_path = os.environ.get("PATH", "") if env_path is None else env_path
    errors: list[str] = []
    seen: dict[str, list[Path]] = {"serialwrap": [], "serialwrapd": []}
    for entry in raw_path.split(os.pathsep):
        if not entry:
            continue
        directory = Path(entry)
        for name in ("serialwrap", "serialwrapd"):
            candidate = directory / name
            if candidate.is_file() and os.access(candidate, os.X_OK):
                resolved = candidate.resolve()
                seen[name].append(resolved)
                if not resolved.is_relative_to(bundle_bin):
                    errors.append(
                        f"PATH 存在非候選包的 {name}（{candidate} -> {resolved}），可能繞過 C8 候選核對"
                    )
    for name in ("serialwrap", "serialwrapd"):
        if not seen[name]:
            errors.append(f"PATH 找不到候選包的 {name}")
        elif not seen[name][0].is_relative_to(bundle_bin):
            errors.append(f"PATH 首位 {name} 不是候選包（實際為 {seen[name][0]}）")
    return list(dict.fromkeys(errors))


def candidate_uses_launcher(implementation: str | None, runtime_sha256: str | None) -> bool:
    """候選的 daemon 是否以固定啟動檔（E3）啟動；只看候選 manifest 宣告，不看受測身分。"""
    from tools.stage3 import python_launcher

    return implementation == "python" and bool(runtime_sha256) and runtime_sha256 == python_launcher.LAUNCHER_SHA256


def verify_live_subject(
    subject: Mapping[str, Any] | None,
    bundle_dir: Path,
    *,
    require_cli_sha: bool = False,
) -> list[str]:
    """C8／T2 live 核對：執行中 daemon（與 CLI）的實作、版本、程式碼指紋、執行檔雜湊必須與候選 manifest 逐項相等。"""
    from realhw import subject as rhw_subject

    if not isinstance(subject, Mapping) or not subject.get("implementation") or subject.get("implementation") == "unknown":
        return ["缺少受測 daemon 身分量測（subject 為空或 unknown）"]
    try:
        candidate = rhw_subject.load_candidate(Path(bundle_dir))
    except rhw_subject.CandidateError as exc:
        return [str(exc.args[0])]
    errors: list[str] = []
    # V053-5d631ff-3：比對哪個欄位由候選 manifest 決定，不由受測身分自述。
    # 固定啟動檔（runtime 雜湊等於 LAUNCHER_SHA256）要比 runtime_sha256；其餘（Rust、Python 直譯器複本）比 image_sha256。
    launcher_mode = candidate_uses_launcher(candidate.implementation, candidate.runtime_sha256)
    has_runtime = "runtime_sha256" in subject
    if launcher_mode and not has_runtime:
        errors.append("候選為固定啟動檔模式，受測身分缺 runtime_sha256")
    elif not launcher_mode and has_runtime:
        errors.append(
            f"候選（{candidate.implementation}）不是固定啟動檔模式，受測身分卻夾帶 runtime_sha256；模式不符"
        )
    judged = dict(subject)
    if not launcher_mode:
        judged.pop("runtime_sha256", None)
    errors.extend(rhw_subject.mismatches(judged, candidate))
    if require_cli_sha or "cli_sha256" in subject:
        try:
            bundle_info = verify_bundle_dir(Path(bundle_dir))
        except ValueError as exc:
            errors.append(str(exc))
        else:
            expected_cli = bundle_info.get("cli_sha256") or ""
            actual_cli = subject.get("cli_sha256")
            if not isinstance(actual_cli, str) or not actual_cli:
                errors.append("缺少受測 CLI 雜湊量測（cli_sha256）")
            elif expected_cli and actual_cli != expected_cli:
                errors.append(f"CLI 雜湊候選為 {expected_cli}、受測為 {actual_cli}")
    return errors


# rm-topo 拓樸的 daemon 實際載入的是 ``DaemonHarness`` 生成的測試 profile（``func-test.yaml``），
# 與候選包出貨的 profiles 是兩份不同內容；兩者都要各自量測，不要求雜湊相同（V053-5d631ff-2）。
EFFECTIVE_PROFILE_SOURCE = "generated:func-test/lib/daemon_harness.py"
EFFECTIVE_PROFILE_FILE = "func-test.yaml"


def _bundle_profiles_dir(bundle_dir: Path) -> tuple[str, Path] | None:
    """候選包自帶的出貨 profiles 目錄；沒有就回 None（rm-topo 不退回 repo 內的檔案）。"""
    root = Path(bundle_dir)
    for label, cand in (
        ("bundle:py", root / "py" / "sw_core" / "assets" / "profiles"),
        ("bundle:assets", root / "assets" / "profiles"),
    ):
        if (cand / "default.yaml").is_file():
            return label, cand
    return None


def measure_topology_profiles(bundle_dir: Path, effective_listing: str) -> dict[str, Any]:
    """量測 rm-topo 拓樸的 profiles 證據：候選出貨樹摘要，加上容器內實際生效的測試 profile。

    ``effective_listing`` 為在 daemon ``--profile-dir`` 內執行 ``sha256sum -- *`` 的輸出。
    出貨樹摘要與候選 manifest 宣告不符、找不到出貨 profiles、或生效目錄沒有生成的測試 profile 時拋 ValueError。
    """
    from sw_core import release_manifest as sw_manifest

    found = _bundle_profiles_dir(bundle_dir)
    if found is None:
        raise ValueError("候選包內找不到出貨 profiles/default.yaml，無法量測出貨 profiles")
    label, shipped_dir = found
    tree_sha = sw_manifest.tree_sha256(str(shipped_dir))
    try:
        manifest = json.loads((Path(bundle_dir) / "release-manifest.json").read_text(encoding="utf-8"))
        declared = declared_profiles_sha256(manifest)
    except (OSError, ValueError, AttributeError):
        declared = None
    if not is_sha256_hex(declared):
        raise ValueError(PROFILES_SHA_MISSING_MSG)
    if declared != tree_sha:
        raise ValueError(
            f"候選出貨 profiles 樹摘要 {tree_sha[:16]}（{label}）與 manifest 宣告 {declared[:16]} 不符"
        )

    files: dict[str, str] = {}
    for line in effective_listing.splitlines():
        parts = line.strip().split(None, 1)
        if len(parts) != 2 or len(parts[0]) != 64:
            continue
        files[parts[1].lstrip("*").strip()] = parts[0].lower()
    if EFFECTIVE_PROFILE_FILE not in files:
        raise ValueError(f"daemon 實際使用的 profile 目錄沒有 {EFFECTIVE_PROFILE_FILE}（量到的檔案：{sorted(files)}）")
    digest = hashlib.sha256()
    for name in sorted(files):
        digest.update(f"{name}\0{files[name]}\n".encode("utf-8"))
    return {
        "profiles_source": label,
        "profiles_tree_sha256": tree_sha,
        "effective_profile_source": EFFECTIVE_PROFILE_SOURCE,
        "effective_profile_sha256": digest.hexdigest(),
        "effective_profile_files": dict(sorted(files.items())),
    }


def verify_topology_profiles(profiles: Any, expected_sha: str) -> list[str]:
    """核對單一 rm-topo 拓樸的 profiles 量測；缺項、出貨摘要與候選不符都回報（量不到就是錯）。"""
    if not isinstance(profiles, Mapping) or not profiles:
        return ["缺少該拓樸自己的 profiles 量測"]
    errors: list[str] = []
    shipped = str(profiles.get("profiles_tree_sha256") or "")
    if not shipped or profiles.get("profiles_source") in (None, "", "missing"):
        errors.append("缺少出貨 profiles 樹摘要量測")
    elif not is_sha256_hex(expected_sha):
        errors.append(f"無法核對出貨 profiles 樹摘要：{PROFILES_SHA_MISSING_MSG}")
    elif shipped != expected_sha:
        errors.append(f"出貨 profiles 樹摘要不符候選 manifest：預期 {expected_sha[:16]}，實得 {shipped[:16]}")
    if not str(profiles.get("effective_profile_sha256") or ""):
        errors.append("缺少實際生效測試 profile 的雜湊量測")
    if not str(profiles.get("effective_profile_source") or ""):
        errors.append("缺少實際生效測試 profile 的生成來源")
    return errors


def discover_case_catalog() -> list[dict[str, Any]]:
    """動態載入兩個 TestPilot plugin registry，回傳完整案例目錄（不寫死數量）。"""
    from serialwrap_regression import core as reg_core
    from serialwrap_reliability import core as rel_core

    catalog: list[dict[str, Any]] = []
    for case in reg_core.load_registry():
        catalog.append({
            "id": str(case.id),
            "plugin": "serialwrap_regression",
            "suite": "regression",
            "group": str(getattr(case, "family", "")),
            "title": str(getattr(case, "title", "")),
            "destructive": bool(getattr(case, "destructive", False)),
            "requires": list(getattr(case, "requires", ()) or ()),
        })
    for case in rel_core.load_registry():
        cid = str(case.id)
        suite = "rm-topo" if cid.startswith("rm-topo-") else "realhw"
        catalog.append({
            "id": cid,
            "plugin": "serialwrap_reliability",
            "suite": suite,
            "group": str(getattr(case, "tier", "")),
            "title": str(getattr(case, "title", "")),
            "destructive": bool(getattr(case, "destructive", False)),
            "requires": list(getattr(case, "requires", ()) or ()),
        })
    return catalog


def select_catalog_scope(
    catalog: Sequence[Mapping[str, Any]],
    *,
    suite: str,
    requested_cases: Sequence[str] | None = None,
) -> list[dict[str, Any]]:
    """依 --suite 與 --case 計算本次應覆蓋的精確案例集合；無效參數拋出 ValueError。"""
    if suite not in VALID_SUITES:
        raise ValueError(f"不支援的 --suite：{suite!r}（僅接受 regression|realhw|rm-topo|all）")
    by_id = {str(item["id"]): dict(item) for item in catalog}
    if suite == "all":
        suite_items = [dict(item) for item in catalog]
    else:
        suite_items = [dict(item) for item in catalog if item["suite"] == suite]

    if not requested_cases:
        return suite_items

    suite_ids = {item["id"] for item in suite_items}
    out: list[dict[str, Any]] = []
    seen: set[str] = set()
    for raw in requested_cases:
        cid = str(raw).strip()
        if not cid:
            raise ValueError("--case 不得為空字串")
        if cid not in by_id:
            raise ValueError(f"未知的 --case：{cid}")
        if cid not in suite_ids:
            raise ValueError(f"案例 {cid} 不屬於 --suite {suite}（其所屬為 {by_id[cid]['suite']}）")
        if cid not in seen:
            seen.add(cid)
            out.append(by_id[cid])
    return out


# ---------------------------------------------------------------- 雙前端一致性（issue 431，F1～F4）

FRONTENDS: tuple[str, ...] = ("plugin", "standalone", "both")
# 與 ``python3 -m realhw --tier p0,p1`` 對應的 realhw 層級；破壞性案例不在比對範圍。
FRONTEND_TIERS = frozenset({"p0", "p1"})
_FRONTEND_COMPARE_FIELDS: tuple[tuple[str, str], ...] = (
    ("verdict", "status"),
    ("category", "category"),
    ("reason_code", "reason_code"),
)


def frontend_scope(scope: Sequence[Mapping[str, Any]]) -> list[dict[str, Any]]:
    """範圍內可做雙前端比對的案例：realhw 的 P0＋P1 非破壞性案例（保持 catalog 順序）。"""
    return [
        dict(item)
        for item in scope
        if str(item.get("suite") or "") == "realhw"
        and str(item.get("group") or "") in FRONTEND_TIERS
        and not item.get("destructive")
    ]


def frontend_arg_errors(frontend: str, suite: str, scope: Sequence[Mapping[str, Any]]) -> list[str]:
    """``--frontend`` 的參數核對；回傳錯誤清單（空清單表示可用）。"""
    if frontend not in FRONTENDS:
        return [f"不支援的 --frontend：{frontend}（僅接受 {'|'.join(FRONTENDS)}）"]
    if frontend == "plugin":
        return []
    if suite != "realhw":
        return [f"--frontend {frontend} 只適用 --suite realhw（目前為 {suite}）"]
    if not frontend_scope(scope):
        return [f"--frontend {frontend} 需要至少一支 P0＋P1 非破壞性 realhw 案例，選定範圍內沒有可比較的案例"]
    return []


def _frontend_row(raw: Mapping[str, Any], *, status: str | None = None) -> dict[str, Any]:
    return {
        "id": str(raw.get("id") or ""),
        "status": status if status is not None else str(raw.get("verdict") or raw.get("status") or "").strip().upper(),
        "category": str(raw.get("category") or ""),
        "reason_code": str(raw.get("reason_code") or ""),
        "reason": str(raw.get("reason") or ""),
    }


def plugin_frontend_rows(report_doc: Mapping[str, Any]) -> list[dict[str, Any]]:
    """plugin 的 ``report.json`` → 逐案比對列。prepare_run 排除的「環境不支援」列為 ENV_UNSUPPORTED。"""
    rows = [_frontend_row(r) for r in (report_doc.get("results") or []) if isinstance(r, Mapping)]
    for ex in report_doc.get("excluded") or []:
        if not isinstance(ex, Mapping):
            continue
        kind = str(ex.get("kind") or "").strip()
        row = _frontend_row(ex, status="ENV_UNSUPPORTED" if kind == "env_unsupported" else f"EXCLUDED:{kind or '?'}")
        row["category"] = row["category"] or "environment"
        rows.append(row)
    return rows


def standalone_frontend_rows(
    report_doc: Mapping[str, Any], *, requires_by_id: Mapping[str, Sequence[str]]
) -> list[dict[str, Any]]:
    """standalone 的 ``report.json`` → 逐案比對列。

    只有「案例需要的能力在本次 preflight 缺項、且原因碼等於缺項原因碼」的環境 SKIP 才視為環境不支援
    （與 plugin 的 prepare_run 排除規則同一個判斷式）；其他 SKIP（例如前置不滿足）維持 SKIP。
    """
    from realhw import harness  # noqa: PLC0415

    meta = report_doc.get("meta") if isinstance(report_doc.get("meta"), Mapping) else {}
    caps = dict(meta.get("capabilities_missing") or {})
    rows: list[dict[str, Any]] = []
    for raw in report_doc.get("results") or []:
        if not isinstance(raw, Mapping):
            continue
        row = _frontend_row(raw)
        if row["status"] == "SKIP" and row["category"] == "environment":
            chosen = harness.pick_missing_capability(requires_by_id.get(row["id"]) or (), caps)
            if chosen is not None and row["reason_code"] == str(caps[chosen]):
                row["status"] = "ENV_UNSUPPORTED"
        rows.append(row)
    return rows


def frontend_identity_problems(plugin_meta: Mapping[str, Any] | None, standalone_meta: Mapping[str, Any] | None) -> list[str]:
    """兩個前端報告的版本與受測 daemon 身分必須相同；任一邊量不到都算不同。"""
    problems: list[str] = []
    pm = plugin_meta if isinstance(plugin_meta, Mapping) else {}
    sm = standalone_meta if isinstance(standalone_meta, Mapping) else {}
    if not pm or not sm:
        return ["兩個前端的報告都必須帶 meta 才能核對版本與受測 daemon 身分"
                f"（plugin={'有' if pm else '缺'}、standalone={'有' if sm else '缺'}）"]
    if str(pm.get("version") or "") != str(sm.get("version") or ""):
        problems.append(f"部署版本不同：plugin={pm.get('version')!r}、standalone={sm.get('version')!r}")
    ps = pm.get("subject") if isinstance(pm.get("subject"), Mapping) else None
    ss = sm.get("subject") if isinstance(sm.get("subject"), Mapping) else None
    if ps is None or ss is None:
        problems.append(
            f"受測 daemon 身分缺漏：plugin={'有' if ps is not None else '缺'}、standalone={'有' if ss is not None else '缺'}"
        )
        return problems
    for key in ("implementation", "version", "code_fingerprint", "image_sha256", "runtime_sha256"):
        if ps.get(key) != ss.get(key):
            problems.append(f"受測 daemon {key} 不同：plugin={ps.get(key)!r}、standalone={ss.get(key)!r}")
    return problems


def _side(row: Mapping[str, Any] | None) -> dict[str, Any] | None:
    if row is None:
        return None
    return {"verdict": row.get("status", ""), "category": row.get("category", ""),
            "reason_code": row.get("reason_code", ""), "reason": row.get("reason", "")}


def _fmt_side(side: Mapping[str, Any] | None) -> str:
    if side is None:
        return "（無此列）"
    return f"verdict={side['verdict']} category={side['category'] or '-'} reason_code={side['reason_code'] or '-'}"


def compare_frontends(
    expected_ids: Sequence[str],
    plugin_rows: Sequence[Mapping[str, Any]],
    standalone_rows: Sequence[Mapping[str, Any]],
    *,
    extra_problems: Sequence[str] = (),
) -> dict[str, Any]:
    """逐案比對兩個前端的 verdict／category／reason_code（F3）。

    不一致、少一案、多一案、重複列、預期集合為空、``extra_problems`` 非空都令 ``consistent=False``；
    兩邊都是 ENV_UNSUPPORTED（且三欄相同）算一致，數量列在 ``counts.env_unsupported_both``。
    """
    expected = [str(i) for i in expected_ids]
    expected_set = set(expected)
    problems: list[str] = [str(p) for p in extra_problems]

    def group(rows: Sequence[Mapping[str, Any]]) -> dict[str, list[Mapping[str, Any]]]:
        out: dict[str, list[Mapping[str, Any]]] = {}
        for row in rows:
            out.setdefault(str(row.get("id") or ""), []).append(row)
        return out

    sides = {"plugin": group(plugin_rows), "standalone": group(standalone_rows)}
    counts = {
        "expected": len(expected), "matched": 0, "mismatched": 0,
        "missing_plugin": 0, "missing_standalone": 0,
        "unexpected_plugin": 0, "unexpected_standalone": 0,
        "duplicate": 0, "env_unsupported_both": 0,
    }
    if not expected:
        problems.append("沒有任何預期比對的案例（不得以空集合判一致）")

    cases: list[dict[str, Any]] = []
    for cid in expected:
        entry: dict[str, Any] = {"id": cid, "plugin": None, "standalone": None, "fields": [], "consistent": False}
        chosen: dict[str, Mapping[str, Any] | None] = {}
        dup = False
        for name in ("plugin", "standalone"):
            rows = sides[name].get(cid) or []
            if not rows:
                counts[f"missing_{name}"] += 1
                problems.append(f"{cid}：{name} 沒有這一案的結果（少一案）")
                chosen[name] = None
            else:
                if len(rows) > 1:
                    dup = True
                    counts["duplicate"] += 1
                    problems.append(f"{cid}：{name} 回報了 {len(rows)} 列（重複）")
                chosen[name] = rows[-1]
        entry["plugin"], entry["standalone"] = _side(chosen["plugin"]), _side(chosen["standalone"])
        if chosen["plugin"] is not None and chosen["standalone"] is not None and not dup:
            diff = [label for label, key in _FRONTEND_COMPARE_FIELDS
                    if str(chosen["plugin"].get(key) or "") != str(chosen["standalone"].get(key) or "")]
            entry["fields"] = diff
            if diff:
                counts["mismatched"] += 1
                problems.append(
                    f"{cid}：{'、'.join(diff)} 不一致 — plugin：{_fmt_side(entry['plugin'])}；"
                    f"standalone：{_fmt_side(entry['standalone'])}"
                )
            else:
                entry["consistent"] = True
                counts["matched"] += 1
                if str(chosen["plugin"].get("status")) == "ENV_UNSUPPORTED":
                    counts["env_unsupported_both"] += 1
        cases.append(entry)

    for name in ("plugin", "standalone"):
        for cid in sides[name]:
            if cid not in expected_set:
                counts[f"unexpected_{name}"] += 1
                problems.append(f"{cid}：{name} 多回報了預期範圍外的案例（多一案）")

    return {
        "compared": True,
        "consistent": not problems,
        "counts": counts,
        "problems": problems,
        "cases": cases,
    }


def render_frontend_section(frontend: Mapping[str, Any]) -> list[str]:
    """雙前端比對的 Markdown 段落（已含空行起首）。"""
    lines = ["", "## 雙前端一致性（plugin vs `python3 -m realhw`）", "",
             f"- 要求的前端：`{frontend.get('requested')}`"]
    cmp = frontend.get("comparison")
    if not isinstance(cmp, Mapping):
        lines.append("- 只以單一前端執行，沒有逐案比對。")
        return lines
    counts = cmp.get("counts") or {}
    lines.append(
        f"- 比對結果：**{'一致' if cmp.get('consistent') else '不一致'}**；預期 {counts.get('expected', 0)} 案、"
        f"一致 {counts.get('matched', 0)}、不一致 {counts.get('mismatched', 0)}、"
        f"plugin 缺 {counts.get('missing_plugin', 0)}／standalone 缺 {counts.get('missing_standalone', 0)}、"
        f"plugin 多 {counts.get('unexpected_plugin', 0)}／standalone 多 {counts.get('unexpected_standalone', 0)}、"
        f"重複 {counts.get('duplicate', 0)}；兩邊都環境不支援 {counts.get('env_unsupported_both', 0)} 案"
    )
    state = frontend.get("start_state")
    if isinstance(state, Mapping):
        lines.append(f"- 兩次執行的起點：{'相同' if state.get('equal') else '不同'}（{state.get('note') or '-'}）")
    for p in cmp.get("problems") or []:
        lines.append(f"- 問題：{p}")
    if cmp.get("cases"):
        lines += ["", "| case | plugin | standalone | 一致 |", "|---|---|---|---|"]
        for case in cmp["cases"]:
            lines.append(
                f"| `{case.get('id')}` | {_fmt_side(case.get('plugin'))} | {_fmt_side(case.get('standalone'))} "
                f"| {'是' if case.get('consistent') else '否'} |"
            )
    return lines


def aggregate_results(
    *,
    catalog: Sequence[Mapping[str, Any]],
    observations: Sequence[Mapping[str, Any]],
    suite: str,
    requested_cases: Sequence[str] | None,
    subject: Mapping[str, Any] | None,
    candidate: Mapping[str, Any] | None,
    elapsed_s: float,
    candidate_errors: Sequence[str] = (),
    run_id: str = "",
    steps: Sequence[Mapping[str, Any]] = (),
    repo_commit: str = "",
    assets: Mapping[str, Any] | None = None,
    frontend: Mapping[str, Any] | None = None,
) -> dict[str, Any]:
    """彙整所有觀測結果，強制每支預期案例恰好一列；任何缺漏、重複、未知、FAIL、SKIP 都判 FAIL。"""
    scope = select_catalog_scope(catalog, suite=suite, requested_cases=requested_cases)
    scope_by_id = {item["id"]: item for item in scope}

    grouped: dict[str, list[dict[str, Any]]] = {}
    unexpected_ids: list[str] = []
    for raw in observations:
        cid = str(raw.get("id") or "").strip()
        if not cid:
            unexpected_ids.append("<empty>")
            continue
        if cid not in scope_by_id:
            unexpected_ids.append(cid)
            continue
        grouped.setdefault(cid, []).append(dict(raw))

    integrity_errors: list[str] = list(candidate_errors)
    missing_ids = [item["id"] for item in scope if item["id"] not in grouped]
    duplicate_ids = [cid for cid, rows in grouped.items() if len(rows) > 1]

    if missing_ids:
        integrity_errors.append(f"漏跑案例（{len(missing_ids)}）：{','.join(missing_ids)}")
    if duplicate_ids:
        integrity_errors.append(f"重複回報案例（{len(duplicate_ids)}）：{','.join(duplicate_ids)}")
    if unexpected_ids:
        integrity_errors.append(f"範圍外／未知案例（{len(unexpected_ids)}）：{','.join(unexpected_ids)}")

    passed = failed = skipped = env_unsupported = 0
    rows_out: list[dict[str, Any]] = []
    for item in scope:
        cid = item["id"]
        obs_list = grouped.get(cid)
        if not obs_list:
            rows_out.append({
                "id": cid,
                "plugin": item["plugin"],
                "suite": item["suite"],
                "group": item["group"],
                "destructive": item["destructive"],
                "status": "MISSING",
                "category": "environment",
                "reason_code": "case_missing",
                "reason": "未產生執行結果（漏跑）",
                "duration_s": 0.0,
            })
            continue

        obs = obs_list[-1]
        status = str(obs.get("status") or "").strip().upper()
        reason = str(obs.get("reason") or "").strip()
        reason_code = str(obs.get("reason_code") or "").strip()
        category = str(obs.get("category") or "").strip()
        try:
            duration_s = float(obs.get("duration_s") or 0.0)
        except (TypeError, ValueError):
            duration_s = 0.0

        if status not in VALID_STATUSES:
            integrity_errors.append(f"案例 {cid} 狀態無效：{status!r}")
            status = "FAIL"
            reason = reason or f"無效狀態：{obs.get('status')!r}"
            reason_code = reason_code or "invalid_status"

        if status == "PASS":
            passed += 1
        elif status == "FAIL":
            failed += 1
        elif status == "SKIP":
            # A6 硬規則：SKIP 視為未通過，不得改寫為 ENV_UNSUPPORTED。
            skipped += 1
        elif status == "ENV_UNSUPPORTED":
            env_unsupported += 1
            if not reason:
                integrity_errors.append(f"環境不支援案例 {cid} 缺少原因說明")

        rows_out.append({
            "id": cid,
            "plugin": item["plugin"],
            "suite": item["suite"],
            "group": item["group"],
            "destructive": item["destructive"],
            "status": status,
            "category": category,
            "reason_code": reason_code,
            "reason": reason,
            "duration_s": round(duration_s, 3),
        })

    if not subject or not subject.get("implementation") or subject.get("implementation") == "unknown":
        integrity_errors.append("缺少有效的受測 daemon 身分（C8）")

    # 沒有任何實際通過的案例（全 ENV_UNSUPPORTED／全 SKIP／全漏跑）一律視為未通過。
    if passed == 0 and failed == 0 and skipped == 0:
        integrity_errors.append("沒有任何實際通過的案例（passed=0）")

    overall = (
        "PASS"
        if (not integrity_errors and failed == 0 and skipped == 0 and passed > 0)
        else "FAIL"
    )

    report: dict[str, Any] = {
        "schema_version": 2,
        "run_id": run_id,
        "repo_commit": repo_commit or detect_repo_commit(),
        "steps": [dict(step) for step in steps],
        "suite": suite,
        "requested_cases": list(requested_cases) if requested_cases else None,
        "overall": overall,
        "elapsed_s": round(float(elapsed_s), 2),
        "candidate": dict(candidate or {}),
        "subject": dict(subject or {}),
        "assets": dict(assets or {}),
        "summary": {
            "total": len(scope),
            "passed": passed,
            "failed": failed,
            "skipped": skipped,
            "env_unsupported": env_unsupported,
            "missing": len(missing_ids),
            "duplicate": len(duplicate_ids),
            "unexpected": len(unexpected_ids),
        },
        "integrity_errors": integrity_errors,
        "cases": rows_out,
    }
    if frontend:
        report["frontend"] = dict(frontend)
    return report


def _status_label(status: str) -> str:
    return {
        "PASS": "PASS",
        "FAIL": "FAIL",
        "SKIP": "SKIP（未通過）",
        "ENV_UNSUPPORTED": "環境不支援",
        "MISSING": "MISSING（漏跑）",
    }.get(status, status)


def render_markdown(report: Mapping[str, Any]) -> str:
    """輸出繁體中文 Markdown 總報表（含測試台 commit、受測 bundle 雜湊、C8 身分、統計與逐支結果表）。"""
    subj = report.get("subject") or {}
    cand = report.get("candidate") or {}
    assets = report.get("assets") or {}
    s = report.get("summary") or {}
    lines = [
        "# TestPilot 容器假板驗證報告",
        "",
        f"- 整體結果：**{report.get('overall')}**",
        f"- 套件範圍：`{report.get('suite')}`；總耗時：{report.get('elapsed_s', 0.0):.2f}s；"
        f"執行代號：`{report.get('run_id') or '-'}`",
        f"- 測試台 commit：`{report.get('repo_commit') or '-'}`",
        f"- 候選安裝包：`{cand.get('implementation', '-')}` `{cand.get('version', '-')}`"
        f"（commit `{cand.get('git_revision') or '-'}`、指紋 `{cand.get('code_fingerprint', '-')}`）",
        f"- 候選雜湊：manifest `{str(cand.get('manifest_sha256') or '-')[:16]}`、"
        f"CLI `{str(cand.get('cli_sha256') or '-')[:16]}`、"
        f"daemon `{str(cand.get('daemon_sha256') or '-')[:16]}`",
        f"- 受測 daemon（C8）：`{subj.get('implementation', 'unknown')}` `{subj.get('version', 'unknown')}`"
        f"（程式碼指紋 `{subj.get('code_fingerprint', 'unknown')}`，映像 `{str(subj.get('image_sha256') or '-')[:16]}`）",
        f"- 總計 **{s.get('total', 0)}** 案：PASS **{s.get('passed', 0)}**／FAIL **{s.get('failed', 0)}**／"
        f"SKIP（未通過）**{s.get('skipped', 0)}**／環境不支援 **{s.get('env_unsupported', 0)}**／"
        f"漏跑 **{s.get('missing', 0)}**／重複 **{s.get('duplicate', 0)}**／未知 **{s.get('unexpected', 0)}**",
    ]
    if assets:
        lines.append(
            f"- 容器資產：profiles 來源 `{assets.get('profiles_source', '-')}`"
            f"（樹摘要 `{str(assets.get('profiles_tree_sha256') or '-')[:16]}`、"
            f"default.yaml `{str(assets.get('default_yaml_sha256') or '-')[:16]}`）、"
            f"tools 來源 `{assets.get('tools_source', '-')}`"
        )
    steps = report.get("steps") or []
    if steps:
        lines.append(
            "- 子步驟結束碼：" + "、".join(f"`{st.get('name')}`={st.get('rc')}" for st in steps)
        )
    errors = report.get("integrity_errors") or []
    if errors:
        lines += ["", "## 完整性／核對錯誤", ""]
        for err in errors:
            lines.append(f"- {err}")
    if report.get("frontend"):
        lines += render_frontend_section(report["frontend"])

    lines += [
        "",
        "## 逐支結果表",
        "",
        "| case | suite | 狀態 | 分類／原因碼 | 耗時(s) | 說明 |",
        "|---|---|---|---|---|---|",
    ]
    for row in report.get("cases") or []:
        code = row.get("reason_code") or "-"
        cat = row.get("category") or ""
        tag = f"{cat}/{code}" if cat and code != "-" else (cat or code)
        reason = str(row.get("reason") or "").replace("|", "\\|").replace("\n", " ")
        lines.append(
            f"| `{row.get('id')}` | {row.get('suite')} | {_status_label(str(row.get('status')))} "
            f"| `{tag}` | {float(row.get('duration_s') or 0.0):.1f} | {reason} |"
        )
    return "\n".join(lines) + "\n"


def _cli_verify_bundle(args: argparse.Namespace) -> int:
    try:
        info = verify_bundle_dir(Path(args.bundle))
    except ValueError as exc:
        print(f"bundle 核對失敗：{exc}", file=sys.stderr)
        return 2
    print(json.dumps(info, ensure_ascii=False, sort_keys=True))
    return 0


def _cli_measure_profiles(args: argparse.Namespace) -> int:
    try:
        info = measure_topology_profiles(Path(args.bundle), sys.stdin.read())
    except ValueError as exc:
        print(f"profiles 量測失敗：{exc}", file=sys.stderr)
        return 2
    print(json.dumps(info, ensure_ascii=False, sort_keys=True))
    return 0


def _cli_check_out_dir(args: argparse.Namespace) -> int:
    stale = find_stale_report_files(Path(args.out))
    if stale:
        print(
            f"拒絕覆寫或混用既有報表／子報告（{args.out}）：{', '.join(stale)}",
            file=sys.stderr,
        )
        return 2
    return 0


def _cli_validate_args(args: argparse.Namespace) -> int:
    catalog = discover_case_catalog()
    try:
        scope = select_catalog_scope(catalog, suite=args.suite, requested_cases=args.case or None)
    except ValueError as exc:
        print(f"參數錯誤：{exc}", file=sys.stderr)
        return 2
    frontend_errs = frontend_arg_errors(getattr(args, "frontend", "plugin"), args.suite, scope)
    if frontend_errs:
        print("參數錯誤：" + "；".join(frontend_errs), file=sys.stderr)
        return 2
    needs_container = any(item["suite"] in ("regression", "realhw") for item in scope)
    needs_rm_topo = any(item["suite"] == "rm-topo" for item in scope)
    print(
        json.dumps(
            {
                "count": len(scope),
                "needs_container": needs_container,
                "needs_rm_topo": needs_rm_topo,
                "shards": plan_shards(scope),
                "ids": [item["id"] for item in scope],
            },
            ensure_ascii=False,
        )
    )
    return 0


def required_step_names(scope: Sequence[Mapping[str, Any]]) -> list[str]:
    """計算本次範圍所有必要子步驟名稱（T1：任一子步驟結束碼遺失一律 FAIL）。"""
    names: list[str] = []
    shards = plan_shards(scope)
    if shards:
        names.append("build-testpilot")
        for sh in shards:
            names.append(f"container-{sh['name']}")
    if any(item.get("suite") == "rm-topo" for item in scope):
        names.append("build-rm-topo")
        names.append("rm-topo")
    return names


def check_required_steps(
    scope: Sequence[Mapping[str, Any]],
    steps: Sequence[Mapping[str, Any]],
) -> list[str]:
    """核對必要子步驟結束碼皆已回報且無重複；缺漏者逐項點名（T1）。"""
    seen_counts: dict[str, int] = {}
    rc_by_name: dict[str, int] = {}
    for st in steps:
        name = str(st.get("name") or "")
        if not name:
            continue
        seen_counts[name] = seen_counts.get(name, 0) + 1
        rc_by_name[name] = int(st.get("rc", 0))

    errors: list[str] = []
    for name, count in seen_counts.items():
        if count > 1:
            errors.append(f"子步驟 {name} 結束碼重複回報（{count} 次）")

    for req in required_step_names(scope):
        if req.startswith("container-") and rc_by_name.get("build-testpilot", 0) != 0:
            continue
        if req == "rm-topo" and rc_by_name.get("build-rm-topo", 0) != 0:
            continue
        if req not in seen_counts:
            errors.append(f"缺少必要子步驟結束碼：{req}")
    return errors


def parse_step_args(raw_steps: Sequence[str]) -> tuple[list[dict[str, Any]], list[str]]:
    """解析 ``--step 名稱=結束碼``；結束碼非 0（含無法解析）一律回報為完整性錯誤。"""
    steps: list[dict[str, Any]] = []
    errors: list[str] = []
    for raw in raw_steps:
        name, sep, rc_text = str(raw).partition("=")
        name = name.strip()
        try:
            rc: int | None = int(rc_text) if sep else None
        except ValueError:
            rc = None
        if not name or rc is None:
            errors.append(f"子步驟結束碼格式無效：{raw!r}")
            continue
        steps.append({"name": name, "rc": rc})
        if rc != 0:
            detail = "（逾時遭終止）" if rc in (124, 137) else ""
            errors.append(f"子步驟 {name} 結束碼 {rc}（非 0）{detail}")
    return steps, errors


def _subject_has_identity(sub_subject: Any) -> bool:
    return (
        isinstance(sub_subject, Mapping)
        and bool(sub_subject.get("implementation"))
        and sub_subject.get("implementation") != "unknown"
    )


def _compare_shard_subjects(
    label: str, ref: Mapping[str, Any], other: Mapping[str, Any], *, launcher_mode: bool | None = None,
) -> list[str]:
    """跨分片比較受測身分；比對 runtime 或 image 欄位由候選 manifest 決定（``launcher_mode``），不看子報告自述。"""
    errors: list[str] = []
    for key in ("implementation", "version", "code_fingerprint"):
        if other.get(key) != ref.get(key):
            errors.append(f"{label} 受測物 {key} 不一致：{ref.get(key)!r} vs {other.get(key)!r}")
    if launcher_mode is None:  # 沒有候選可依據（僅單元測試直接呼叫）時才退回比較兩者自身
        launcher_mode = "runtime_sha256" in ref
    key = "runtime_sha256" if launcher_mode else "image_sha256"
    if other.get(key) != ref.get(key):
        errors.append(f"{label} 受測物 {key} 不一致：{ref.get(key)!r} vs {other.get(key)!r}")
    if "cli_sha256" in ref or "cli_sha256" in other:
        if other.get("cli_sha256") != ref.get("cli_sha256"):
            errors.append(
                f"{label} 受測物 cli_sha256 不一致：{ref.get('cli_sha256')!r} vs {other.get('cli_sha256')!r}"
            )
    return errors


def _check_frontend_doc(name: str, fdoc: Any, requested: str) -> list[str]:
    """realhw 分片子報告的前端宣告必須與本次要求相同；``both`` 另須帶一致的逐案比對（fail-closed）。"""
    declared = str(fdoc.get("requested") or "") if isinstance(fdoc, Mapping) else "plugin"
    if fdoc is not None and not isinstance(fdoc, Mapping):
        return [f"子報告 {name} 的 frontend 欄位格式無效"]
    if declared != requested:
        return [f"子報告 {name} 宣告的前端（{declared or '未宣告'}）與本次要求的前端（{requested}）不符"]
    if requested != "both":
        return []
    cmp = fdoc.get("comparison") if isinstance(fdoc, Mapping) else None
    if not isinstance(cmp, Mapping) or not cmp.get("compared"):
        reason = ""
        if isinstance(cmp, Mapping) and cmp.get("problems"):
            reason = "：" + "；".join(str(p) for p in cmp["problems"])
        return [f"子報告 {name} 沒有完成雙前端逐案比對{reason}"]
    if cmp.get("consistent") is not True:
        probs = [str(p) for p in cmp.get("problems") or []] or ["comparison.consistent 不是 true"]
        return [f"雙前端比對不一致：{p}" for p in probs]
    return []


def load_sub_reports(
    inputs: Sequence[str],
    *,
    run_id: str,
    scope: Sequence[Mapping[str, Any]],
    bundle_dir: Path | None = None,
    candidate: Mapping[str, Any] | None = None,
    frontend: str = "plugin",
    frontend_out: dict[str, Any] | None = None,
) -> tuple[list[dict[str, Any]], dict[str, Any], dict[str, Any], list[str]]:
    """讀取子報告並逐分片、逐拓樸核對身分與資產（T1／T2／V053-dab4b0c-2）。

    缺檔、無法解析、或不屬於本次執行（run_id 不符）者一律列錯誤且不採用其結果；
    任何有 PASS／非 FAIL 結果的分片或 rm-topo 拓樸缺少獨立量測或與候選不符時一律 FAIL，絕不借用旁片身分。
    ``scope`` 決定固定的「分片 → 案例」清單（V053-5d631ff-1）：每個預定分片恰有一份子報告，
    宣告的分片名稱必須在清單內，且其案例集合與清單完全相同（放錯分片、多報、少報都 FAIL）。
    """
    observations: list[dict[str, Any]] = []
    subject: dict[str, Any] = {}
    assets: dict[str, Any] = {}
    errors: list[str] = []
    expected_profiles_sha = str((candidate or {}).get("profiles_sha256") or "")
    if candidate is not None and not is_sha256_hex(expected_profiles_sha):
        errors.append(PROFILES_SHA_MISSING_MSG)
    launcher_mode: bool | None = (
        candidate_uses_launcher(candidate.get("implementation"), candidate.get("runtime_sha256"))
        if candidate else None
    )
    expected_cases = expected_shard_cases(scope)
    case_owner = {cid: name for name, ids in expected_cases.items() for cid in ids}
    seen_shards: dict[str, str] = {}

    for src in inputs:
        path = Path(src)
        if not path.is_file():
            errors.append(f"缺少子報告檔案：{path.name}")
            continue
        try:
            doc = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError) as exc:
            errors.append(f"子報告 {path.name} 無法解析：{type(exc).__name__}")
            continue
        if not isinstance(doc, dict):
            errors.append(f"子報告 {path.name} 頂層不是 JSON object")
            continue
        got = doc.get("run_id")
        if not run_id or got != run_id:
            errors.append(f"子報告 {path.name} 不屬於本次執行（run_id={got!r}，預期 {run_id!r}），其結果不採用")
            continue

        declared_shard = doc.get("shard")
        shard_name = str(declared_shard) if isinstance(declared_shard, str) and declared_shard else ""
        doc_obs = [o for o in (doc.get("observations") or []) if isinstance(o, Mapping)]
        observations.extend(doc_obs)
        for err in doc.get("runner_errors") or []:
            errors.append(f"子報告 {path.name}（分片 {shard_name or '未宣告'}）執行器錯誤：{err}")
        for err in doc.get("candidate_errors") or []:
            errors.append(str(err))

        # V053-5d631ff-1：分片名稱必須在固定清單內，且每個預定分片只收一份、案例集合與清單相同。
        if not shard_name:
            errors.append(
                f"子報告 {path.name} 未宣告分片（shard）；預定分片：{', '.join(sorted(expected_cases)) or '無'}"
            )
            continue
        if shard_name not in expected_cases:
            errors.append(
                f"子報告 {path.name} 宣告的分片 {shard_name} 不在本次預定分片內"
                f"（預定：{', '.join(sorted(expected_cases)) or '無'}）"
            )
            continue
        if shard_name in seen_shards:
            errors.append(f"分片 {shard_name} 重複回報（{seen_shards[shard_name]} 與 {path.name}）")
        seen_shards.setdefault(shard_name, path.name)
        if shard_name == "realhw":
            errors.extend(_check_frontend_doc(path.name, doc.get("frontend"), frontend))
            if isinstance(doc.get("frontend"), Mapping) and frontend_out is not None:
                frontend_out.update(dict(doc["frontend"]))
        reported_ids = [str(o.get("id") or "") for o in doc_obs]
        for cid in dict.fromkeys(reported_ids):
            if cid not in expected_cases[shard_name]:
                errors.append(
                    f"分片 {shard_name} 的子報告 {path.name} 回報了不屬於它的案例 {cid or '<empty>'}"
                    f"（預定分片：{case_owner.get(cid, '範圍外')}）"
                )
        absent = [cid for cid in expected_cases[shard_name] if cid not in reported_ids]
        if absent:
            errors.append(f"分片 {shard_name} 的子報告 {path.name} 缺少預定案例：{', '.join(absent)}")

        has_pass = any(str(o.get("status") or "").strip().upper() == "PASS" for o in doc_obs)
        has_fail = any(str(o.get("status") or "").strip().upper() == "FAIL" for o in doc_obs)
        needs_identity = has_pass or (bool(doc_obs) and not has_fail)

        sub_subject = doc.get("subject")
        if not _subject_has_identity(sub_subject):
            if needs_identity:
                errors.append(f"子報告 {path.name}（分片 {shard_name}）缺少有效的受測 daemon 身分量測（C8）")
        else:
            sub_subject_dict = dict(sub_subject)
            if bundle_dir is not None:
                for err in verify_live_subject(sub_subject_dict, bundle_dir, require_cli_sha=True):
                    errors.append(f"子報告 {path.name}（分片 {shard_name}）C8 核對失敗：{err}")
            if not subject:
                subject = sub_subject_dict
            else:
                errors.extend(_compare_shard_subjects(
                    f"子報告 {path.name}（分片 {shard_name}）", subject, sub_subject_dict, launcher_mode=launcher_mode,
                ))

        # rm-topo 分片：每個 PASS 拓樸皆須在 topology_subjects 有獨立量測並逐一核對候選（V053-dab4b0c-2／T2）。
        rm_topo_obs = [o for o in doc_obs if str(o.get("id") or "").startswith("rm-topo-")]
        if shard_name == "rm-topo" or rm_topo_obs:
            topo_subjects = doc.get("topology_subjects")
            topo_profiles = doc.get("topology_profiles")
            for obs in rm_topo_obs:
                cid = str(obs.get("id") or "")
                st = str(obs.get("status") or "").strip().upper()
                t_subj = topo_subjects.get(cid) if isinstance(topo_subjects, Mapping) else None
                if _subject_has_identity(t_subj):
                    t_subj_dict = dict(t_subj)
                    if bundle_dir is not None:
                        for err in verify_live_subject(t_subj_dict, bundle_dir, require_cli_sha=True):
                            errors.append(f"子報告 {path.name} 拓樸 {cid} C8 核對失敗：{err}")
                    if subject:
                        errors.extend(_compare_shard_subjects(
                            f"子報告 {path.name} 拓樸 {cid}", subject, t_subj_dict, launcher_mode=launcher_mode,
                        ))
                elif st == "PASS":
                    errors.append(f"子報告 {path.name} 拓樸 {cid} 通過但缺少獨立受測身分量測（C8）")
                # V053-5d631ff-2：每個未失敗的拓樸各自帶 profiles 量測，不借用旁案或其他分片的資產證據。
                if st != "FAIL":
                    t_profiles = topo_profiles.get(cid) if isinstance(topo_profiles, Mapping) else None
                    for err in verify_topology_profiles(t_profiles, expected_profiles_sha):
                        errors.append(f"子報告 {path.name} 拓樸 {cid} profiles 核對失敗：{err}")

        # 容器分片：每個分片各自核對 profiles 資產量測與跨分片一致性（T2）。
        is_container_shard = shard_name in SHARD_ORDER
        sub_assets = doc.get("assets")
        if is_container_shard and needs_identity:
            if not isinstance(sub_assets, Mapping) or not sub_assets.get("profiles_tree_sha256") or sub_assets.get("profiles_source") in (None, "", "missing"):
                errors.append(f"子報告 {path.name}（分片 {shard_name}）缺少 profiles 資產量測（T2）")
            else:
                sub_assets_dict = dict(sub_assets)
                if not is_sha256_hex(expected_profiles_sha):
                    errors.append(
                        f"子報告 {path.name}（分片 {shard_name}）無法核對 profiles 樹摘要：{PROFILES_SHA_MISSING_MSG}"
                    )
                elif str(sub_assets_dict.get("profiles_tree_sha256") or "") != expected_profiles_sha:
                    errors.append(
                        f"子報告 {path.name}（分片 {shard_name}）profiles 樹摘要不符候選 manifest："
                        f"預期 {expected_profiles_sha[:16]}，實得 {str(sub_assets_dict.get('profiles_tree_sha256') or '')[:16]}"
                    )
                if not assets:
                    assets = sub_assets_dict
                else:
                    for akey in ("profiles_tree_sha256", "default_yaml_sha256"):
                        if sub_assets_dict.get(akey) != assets.get(akey):
                            errors.append(
                                f"子報告 {path.name}（分片 {shard_name}）資產 {akey} 與其他分片不一致："
                                f"{assets.get(akey)!r} vs {sub_assets_dict.get(akey)!r}"
                            )
        elif isinstance(sub_assets, Mapping) and sub_assets and not assets:
            assets = dict(sub_assets)

    for name, ids in expected_cases.items():
        if name not in seen_shards:
            errors.append(f"缺少預定分片 {name} 的有效子報告（案例：{', '.join(ids)}）")

    return observations, subject, assets, errors


def _cli_aggregate(args: argparse.Namespace) -> int:
    catalog = discover_case_catalog()
    scope = select_catalog_scope(catalog, suite=args.suite, requested_cases=args.case or None)
    bundle_path = Path(args.bundle)
    try:
        candidate = verify_bundle_dir(bundle_path)
    except ValueError as exc:
        print(f"bundle 核對失敗：{exc}", file=sys.stderr)
        return 2
    steps, candidate_errors = parse_step_args(args.step or [])
    candidate_errors.extend(check_required_steps(scope, steps))
    frontend = str(getattr(args, "frontend", "plugin") or "plugin")
    candidate_errors.extend(frontend_arg_errors(frontend, args.suite, scope))
    frontend_doc: dict[str, Any] = {}
    observations, subject, assets, sub_errors = load_sub_reports(
        args.input or [],
        run_id=args.run_id,
        scope=scope,
        bundle_dir=bundle_path,
        candidate=candidate,
        frontend=frontend,
        frontend_out=frontend_doc,
    )
    candidate_errors.extend(sub_errors)

    if subject:
        candidate_errors.extend(verify_live_subject(subject, bundle_path, require_cli_sha=True))

    report = aggregate_results(
        catalog=catalog,
        observations=observations,
        suite=args.suite,
        requested_cases=args.case or None,
        subject=subject,
        candidate=candidate,
        elapsed_s=args.elapsed,
        candidate_errors=list(dict.fromkeys(candidate_errors)),
        run_id=args.run_id,
        steps=steps,
        repo_commit=args.repo_commit or detect_repo_commit(),
        assets=assets,
        frontend=(frontend_doc or {"requested": frontend, "comparison": None}) if frontend != "plugin" else None,
    )
    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "testpilot-report.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    (out_dir / "testpilot-report.md").write_text(render_markdown(report), encoding="utf-8")
    s = report["summary"]
    print(
        f"[testpilot-container] overall={report['overall']} total={s['total']} "
        f"pass={s['passed']} fail={s['failed']} skip={s['skipped']} "
        f"env_unsupported={s['env_unsupported']} missing={s['missing']} "
        f"elapsed={report['elapsed_s']:.2f}s"
    )
    return 0 if report["overall"] == "PASS" else 1


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="容器假板 TestPilot 驗證核對與報表彙整工具")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_vb = sub.add_parser("verify-bundle")
    p_vb.add_argument("--bundle", required=True)
    p_vb.set_defaults(func=_cli_verify_bundle)

    p_mp = sub.add_parser("measure-profiles", help="由 stdin 讀 sha256sum 清單，輸出 rm-topo 拓樸的 profiles 量測 JSON")
    p_mp.add_argument("--bundle", required=True)
    p_mp.set_defaults(func=_cli_measure_profiles)

    p_co = sub.add_parser("check-out-dir")
    p_co.add_argument("--out", required=True)
    p_co.set_defaults(func=_cli_check_out_dir)

    p_va = sub.add_parser("validate-args")
    p_va.add_argument("--suite", required=True)
    p_va.add_argument("--case", action="append", default=[])
    p_va.add_argument("--frontend", default="plugin", help="plugin|standalone|both（後兩者只適用 realhw）")
    p_va.set_defaults(func=_cli_validate_args)

    p_ag = sub.add_parser("aggregate")
    p_ag.add_argument("--bundle", required=True)
    p_ag.add_argument("--suite", required=True)
    p_ag.add_argument("--case", action="append", default=[])
    p_ag.add_argument("--input", action="append", default=[])
    p_ag.add_argument("--out", required=True)
    p_ag.add_argument("--elapsed", type=float, default=0.0)
    p_ag.add_argument("--run-id", required=True, help="本次執行代號；子報告的 run_id 必須相同")
    p_ag.add_argument("--repo-commit", default="", help="測試台 repo HEAD commit")
    p_ag.add_argument("--step", action="append", default=[], help="子步驟結束碼，格式 名稱=結束碼")
    p_ag.add_argument("--frontend", default="plugin", help="本次要求的前端（plugin|standalone|both）")
    p_ag.set_defaults(func=_cli_aggregate)

    ns = parser.parse_args(argv)
    return int(ns.func(ns))


if __name__ == "__main__":
    raise SystemExit(main())
