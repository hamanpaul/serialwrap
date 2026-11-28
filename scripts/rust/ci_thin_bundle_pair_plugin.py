"""以 pytest 完成選取與 deselect 後的 item fixture 回報 bundle pair 需求。"""
from __future__ import annotations

import json
import os
from pathlib import Path

import pytest


@pytest.hookimpl(tryfirst=True)
def pytest_configure(config: pytest.Config) -> None:
    output_dir_raw = os.environ.get("SW_CI_THIN_BUNDLE_PAIR_OUTPUT_DIR")
    if not output_dir_raw:
        return

    output_dir = Path(output_dir_raw)
    output_dir.mkdir(parents=True, exist_ok=True)
    output_paths = {
        "xmlpath": output_dir / "junit.xml",
        "junitxml": output_dir / "junit.xml",
        "log_file": output_dir / "pytest.log",
        "htmlpath": output_dir / "pytest.html",
        "json_report_file": output_dir / "pytest-report.json",
        "report_log": output_dir / "pytest-report.log",
    }
    for option, destination in output_paths.items():
        if getattr(config.option, option, None):
            setattr(config.option, option, str(destination))

    cov_destinations = {
        "annotate": output_dir / "coverage-annotate",
        "html": output_dir / "coverage-html",
        "json": output_dir / "coverage.json",
        "lcov": output_dir / "coverage.lcov",
        "xml": output_dir / "coverage.xml",
    }
    cov_reports = getattr(config.option, "cov_report", None)
    if cov_reports:
        redirected = []
        for report in cov_reports:
            if not isinstance(report, str):
                redirected.append(report)
                continue
            report_type = report.partition(":")[0]
            destination = cov_destinations.get(report_type)
            redirected.append(f"{report_type}:{destination}" if destination else report)
        config.option.cov_report = redirected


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
