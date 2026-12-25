#!/usr/bin/env python3
"""於主機端以隔離資源執行 rm-topo 五支拓樸案例（完全不碰主機正式 daemon／設定／tty）。

直接呼叫 ``realhw.cases.remote._run_candidate_topology``（共用 C7／C10 候選核對與
``drivers.classify_topology_run`` 分類規則），並加上：
- ``sw-v053-tp-<run_id>-*`` 專屬映像、容器與網路前綴、``--pids-limit 2000``、``--memory 8g``；
- 唯一 16 碼十六進位 ``SW_STAGE3_RESOURCE_TAG``（避免退回 ``rhw<pid>`` 子字串清掃，V053-767220f-5）；
- ``DOCKER_LABEL=sw.v053.tp.run_id=<run_id>`` 標籤與純標籤收尾清理；
- 僅由 ``remote_tunnel_test.sh`` 實測印出的 ``候選核對量測：`` JSON 填寫 ``subject``（不抄寫 manifest，V053-767220f-8）。
"""
from __future__ import annotations

import argparse
import json
import os
import secrets
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
for _p in (str(REPO_ROOT / "regression"), str(REPO_ROOT / "reliability"), str(REPO_ROOT)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from realhw import harness  # noqa: E402
from realhw.cases import remote  # noqa: E402
from scripts.docker import testpilot_report as tp_rep  # noqa: E402

RESOURCE_TAG_ENV = "SW_STAGE3_RESOURCE_TAG"
DOCKER_LABEL_ENV = "DOCKER_LABEL"
MEASURED_SUBJECT_MARKER = "候選核對量測："
MEASURED_PROFILES_MARKER = "候選 profiles 量測："

RM_TOPO_MAP: dict[str, str] = {
    "rm-topo-direct": "direct",
    "rm-topo-nat-host": "nat_host",
    "rm-topo-dual-nat": "dual_nat",
    "rm-topo-agent-pull": "agent_pull",
    "rm-topo-gwports": "gwports",
}


def _normalize_measured_subject(raw: dict[str, Any]) -> dict[str, Any]:
    """保留容器實測身分欄位（含 cli_sha256 與啟動檔模式之 runtime_sha256；絕不以 manifest 補值）。"""
    out: dict[str, Any] = {
        "implementation": str(raw.get("implementation") or ""),
        "version": str(raw.get("version") or ""),
        "code_fingerprint": str(raw.get("code_fingerprint") or ""),
        "image_sha256": str(raw.get("image_sha256") or ""),
    }
    if "cli_sha256" in raw:
        out["cli_sha256"] = raw.get("cli_sha256")
    if "runtime_sha256" in raw:
        out["runtime_sha256"] = raw.get("runtime_sha256")
    return out


def _compare_subjects(label: str, ref: dict[str, Any], other: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    for key in ("implementation", "version", "code_fingerprint"):
        if ref.get(key) != other.get(key):
            errors.append(f"{label} 實測受測物 {key} 不一致：{ref.get(key)!r} vs {other.get(key)!r}")
    ref_launcher = "runtime_sha256" in ref
    other_launcher = "runtime_sha256" in other
    if ref_launcher != other_launcher:
        errors.append(f"{label} 實測受測物啟動檔模式不一致（runtime_sha256 存在與否不同）")
    elif ref_launcher:
        if ref.get("runtime_sha256") != other.get("runtime_sha256"):
            errors.append(
                f"{label} 實測受測物 runtime_sha256 不一致：{ref.get('runtime_sha256')!r} vs {other.get('runtime_sha256')!r}"
            )
    else:
        if ref.get("image_sha256") != other.get("image_sha256"):
            errors.append(
                f"{label} 實測受測物 image_sha256 不一致：{ref.get('image_sha256')!r} vs {other.get('image_sha256')!r}"
            )
    if "cli_sha256" in ref or "cli_sha256" in other:
        if ref.get("cli_sha256") != other.get("cli_sha256"):
            errors.append(f"{label} 實測受測物 cli_sha256 不一致：{ref.get('cli_sha256')!r} vs {other.get('cli_sha256')!r}")
    return errors


def _extract_measured_subjects(log_path: Path) -> list[dict[str, Any]]:
    """從 remote_tunnel_test.sh 的執行 log 抽出容器內實測的 daemon 身分 JSON（V053-767220f-8）。"""
    if not log_path.is_file():
        return []
    out: list[dict[str, Any]] = []
    for line in log_path.read_text(encoding="utf-8", errors="replace").splitlines():
        idx = line.find(MEASURED_SUBJECT_MARKER)
        if idx < 0:
            continue
        raw = line[idx + len(MEASURED_SUBJECT_MARKER) :].strip()
        try:
            doc = json.loads(raw)
        except ValueError:
            continue
        if isinstance(doc, dict) and doc.get("implementation"):
            out.append(_normalize_measured_subject(doc))
    return out


def _extract_measured_profiles(log_path: Path) -> list[dict[str, Any]]:
    """從 remote_tunnel_test.sh 的 log 抽出該拓樸容器內量到的 profiles JSON（V053-5d631ff-2）。"""
    if not log_path.is_file():
        return []
    out: list[dict[str, Any]] = []
    for line in log_path.read_text(encoding="utf-8", errors="replace").splitlines():
        idx = line.find(MEASURED_PROFILES_MARKER)
        if idx < 0:
            continue
        try:
            doc = json.loads(line[idx + len(MEASURED_PROFILES_MARKER) :].strip())
        except ValueError:
            continue
        if isinstance(doc, dict) and doc.get("profiles_tree_sha256"):
            out.append(doc)
    return out


def _sweep_by_label(label: str) -> None:
    """只依精確標籤清理本次執行建立的容器與網路，絕不使用 name= 子字串比對。"""
    try:
        ps = subprocess.run(
            ["docker", "ps", "-aq", "--filter", f"label={label}"],
            capture_output=True,
            text=True,
            check=False,
        )
        cids = [x.strip() for x in (ps.stdout or "").splitlines() if x.strip()]
        if cids:
            subprocess.run(["docker", "rm", "-f", *cids], capture_output=True, text=True, check=False)
        nets = subprocess.run(
            ["docker", "network", "ls", "-q", "--filter", f"label={label}"],
            capture_output=True,
            text=True,
            check=False,
        )
        nids = [x.strip() for x in (nets.stdout or "").splitlines() if x.strip()]
        if nids:
            subprocess.run(["docker", "network", "rm", *nids], capture_output=True, text=True, check=False)
    except OSError:
        pass


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="執行候選安裝包的 rm-topo 五支容器拓樸案例")
    parser.add_argument("--bundle", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--image-tag", required=True)
    parser.add_argument("--container-prefix", required=True)
    parser.add_argument("--network-prefix", required=True)
    parser.add_argument("--case", action="append", default=[])
    parser.add_argument("--run-id", required=True, help="入口腳本產生的執行代號，原樣寫進子報告")
    args = parser.parse_args(argv)

    t0 = time.monotonic()
    bundle = Path(args.bundle).expanduser().resolve()
    out_dir = Path(args.out).expanduser().resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    raw_dir = out_dir / "raw-rm-topo"
    raw_dir.mkdir(parents=True, exist_ok=True)

    run_label = f"sw.v053.tp.run_id={args.run_id}"
    observations: list[dict[str, Any]] = []
    candidate_errors: list[str] = []
    runner_errors: list[str] = []
    subject_doc: dict[str, Any] = {}
    topology_subjects: dict[str, dict[str, Any]] = {}
    topology_profiles: dict[str, dict[str, Any]] = {}
    rc = 1
    try:
        cand_info = tp_rep.verify_bundle_dir(bundle)
        selected = list(args.case) if args.case else list(RM_TOPO_MAP)
        for cid in selected:
            if cid not in RM_TOPO_MAP:
                raise ValueError(f"未知 rm-topo 案例：{cid}")

        measured_by_topo: list[tuple[str, dict[str, Any]]] = []
        # 隔離環境變數：絕不讀取主機 ~/.config/serialwrap 或 ~/.local/state/serialwrap。
        with tempfile.TemporaryDirectory(prefix="sw-tp-rmtopo-") as iso_tmp:
            iso_root = Path(iso_tmp)
            old_env = dict(os.environ)
            try:
                os.environ["IMAGE_TAG"] = args.image_tag
                os.environ["SKIP_BUILD"] = "1"
                os.environ["CONTAINER_PREFIX"] = args.container_prefix
                os.environ["NETWORK_PREFIX"] = args.network_prefix
                os.environ["DOCKER_PIDS_LIMIT"] = "2000"
                os.environ["DOCKER_MEMORY_LIMIT"] = "8g"
                os.environ["XDG_CONFIG_HOME"] = str(iso_root / "xdg-config")
                os.environ["XDG_STATE_HOME"] = str(iso_root / "xdg-state")
                # V053-767220f-5：自產唯一 16 碼十六進位 tag 與精確標籤，不退回 rhw<pid> 子字串清掃。
                os.environ[RESOURCE_TAG_ENV] = secrets.token_hex(8)
                os.environ[DOCKER_LABEL_ENV] = run_label

                cfg = {
                    "candidate_bundle": str(bundle),
                    "serialwrap_exe": str(bundle / cand_info["cli_path"]),
                    "expected_implementation": cand_info["implementation"],
                }
                for cid in selected:
                    topo = RM_TOPO_MAP[cid]
                    print(f"[rm-topo] 執行 {cid}（topo={topo}）", flush=True)
                    case_dir = raw_dir / cid
                    case_dir.mkdir(parents=True, exist_ok=True)
                    ctx = harness.Ctx(
                        cfg=cfg,
                        report_dir=raw_dir,
                        case_dir=case_dir,
                        sw=None,
                        tmux=None,
                        usbipd=None,
                        systemd=None,
                    )
                    ct0 = time.monotonic()
                    res = remote._run_candidate_topology(ctx, topo)
                    dur = time.monotonic() - ct0
                    verdict = str(res.verdict).upper()
                    status = verdict if verdict in ("PASS", "FAIL", "SKIP") else "FAIL"
                    observations.append({
                        "id": cid,
                        "status": status,
                        "category": str(res.category or ""),
                        "reason_code": str(res.reason_code or ""),
                        "reason": str(res.reason or ""),
                        "duration_s": round(dur, 3),
                    })
                    # V053-dab4b0c-2／T2：每個拓樸各自從自己的 log 量測並獨立核對，絕不借用旁案身分。
                    topo_measured = _extract_measured_subjects(case_dir / f"{topo}.log")
                    if not topo_measured:
                        topology_subjects[cid] = {}
                        if status == "PASS":
                            candidate_errors.append(
                                f"rm-topo 案例 {cid}（topo={topo}）通過但 log 缺少獨立受測身分量測（C8）"
                            )
                    else:
                        first_t = topo_measured[0]
                        for extra_t in topo_measured[1:]:
                            candidate_errors.extend(_compare_subjects(f"rm-topo {cid}", first_t, extra_t))
                        for err in tp_rep.verify_live_subject(first_t, bundle, require_cli_sha=True):
                            candidate_errors.append(f"rm-topo {cid} C8 核對失敗：{err}")
                        topology_subjects[cid] = first_t
                        measured_by_topo.append((cid, first_t))
                    # V053-5d631ff-2：每個拓樸各自量測 profiles（出貨樹摘要＋實際生效的測試 profile），量不到不借用旁案。
                    topo_profiles = _extract_measured_profiles(case_dir / f"{topo}.log")
                    topology_profiles[cid] = topo_profiles[0] if topo_profiles else {}
                    if status != "FAIL":
                        for err in tp_rep.verify_topology_profiles(
                            topology_profiles[cid], str(cand_info.get("profiles_sha256") or "")
                        ):
                            candidate_errors.append(f"rm-topo {cid} profiles 核對失敗：{err}")
            finally:
                os.environ.clear()
                os.environ.update(old_env)
                _sweep_by_label(run_label)

        # V053-767220f-8／V053-dab4b0c-2：只採用各拓樸實測到的身分，絕不從 manifest 抄寫。
        if measured_by_topo:
            first_cid, subject_doc = measured_by_topo[0]
            for other_cid, other_subj in measured_by_topo[1:]:
                candidate_errors.extend(
                    _compare_subjects(f"rm-topo（{first_cid} vs {other_cid}）", subject_doc, other_subj)
                )
        rc = 0
    except Exception as exc:  # noqa: BLE001 - 執行器自身的任何失敗都要寫進子報告
        runner_errors.append(f"{type(exc).__name__}: {exc}")
        print(f"rm-topo 執行器失敗：{type(exc).__name__}: {exc}", file=sys.stderr)
        rc = 3
    finally:
        (out_dir / "rm-topo-results.json").write_text(
            json.dumps(
                {
                    "run_id": args.run_id,
                    "shard": "rm-topo",
                    "subject": subject_doc,
                    "topology_subjects": topology_subjects,
                    "topology_profiles": topology_profiles,
                    "candidate_errors": list(dict.fromkeys(candidate_errors)),
                    "runner_errors": runner_errors,
                    "observations": observations,
                    "elapsed_s": round(time.monotonic() - t0, 2),
                },
                ensure_ascii=False,
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
