"""以 pytest 完成選取與 deselect 後的 item fixture 回報 bundle pair 需求。"""
from __future__ import annotations

import json
import os
from pathlib import Path

import pytest


@pytest.hookimpl(trylast=True)
def pytest_collection_finish(session: pytest.Session) -> None:
    report_path = os.environ["SW_CI_THIN_BUNDLE_PAIR_REPORT"]
    pair_nodeids = [
        item.nodeid
        for item in session.items
        if "update_bundles" in item.fixturenames
    ]
    Path(report_path).write_text(
        json.dumps(
            {
                "pair_nodeids": pair_nodeids,
                "required": bool(pair_nodeids),
            },
            ensure_ascii=False,
            sort_keys=True,
        )
        + "\n",
        encoding="utf-8",
    )
