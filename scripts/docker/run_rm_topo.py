#!/usr/bin/env python3
"""於主機端以隔離資源執行 rm-topo 五支拓樸案例（完全不碰主機正式 daemon／設定／tty）。

直接呼叫 ``realhw.cases.remote._run_candidate_topology``（共用 C7／C10 候選核對與
``drivers.classify_topology_run`` 分類規則），但使用 ``sw-v053-tp-<run_id>-*`` 的專屬映像、
容器與網路前綴、``--pids-limit 2000`` 與 ``--memory 8g``。
"""
from __future__ import annotations

import argparse
import json
import os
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

RM_TOPO_MAP: dict[str, str] = {
    "rm-topo-direct": "direct",
    "rm-topo-nat-host": "nat_host",
    "rm-topo-dual-nat": "dual_nat",
    "rm-topo-agent-pull": "agent_pull",
    "rm-topo-gwports": "gwports",
}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="執行候選安裝包的 rm-topo 五支容器拓樸案例")
    parser.add_argument("--bundle", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--image-tag", required=True)
    parser.add_argument("--container-prefix", required=True)
    parser.add_argument("--network-prefix", required=True)
    parser.add_argument("--case", action="append", default=[])
    args = parser.parse_args(argv)

    t0 = time.monotonic()
    bundle = Path(args.bundle).expanduser().resolve()
    out_dir = Path(args.out).expanduser().resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    raw_dir = out_dir / "raw-rm-topo"
    raw_dir.mkdir(parents=True, exist_ok=True)

    cand_info = tp_rep.verify_bundle_dir(bundle)
    selected = list(args.case) if args.case else list(RM_TOPO_MAP)
    for cid in selected:
        if cid not in RM_TOPO_MAP:
            raise SystemExit(f"未知 rm-topo 案例：{cid}")

    # 隔離環境變數：絕不讀取主機 ~/.config/serialwrap 或 ~/.local/state/serialwrap。
    observations: list[dict[str, Any]] = []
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
            os.environ.pop("SW_STAGE3_RESOURCE_TAG", None)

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
        finally:
            os.environ.clear()
            os.environ.update(old_env)

    # rm-topo 本身已在每支案例內經 remote_tunnel_test.sh 的 assert_bundle_daemon 驗證 daemon 身分；
    # 若單獨執行 --suite rm-topo，填入已核對通過之候選身分供總表呈報（僅全案皆非 candidate_unusable 時）。
    subject_doc: dict[str, Any] = {}
    if observations and all(o.get("reason_code") != "candidate_unusable" for o in observations):
        subject_doc = {
            "implementation": cand_info["implementation"],
            "version": cand_info["version"],
            "code_fingerprint": cand_info["code_fingerprint"],
            "image_sha256": cand_info["daemon_sha256"],
        }

    (out_dir / "rm-topo-results.json").write_text(
        json.dumps(
            {
                "subject": subject_doc,
                "candidate_errors": [],
                "observations": observations,
                "elapsed_s": round(time.monotonic() - t0, 2),
            },
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
