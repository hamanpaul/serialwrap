"""以 pytest 完成選取與 deselect 後的 item fixture 回報 bundle pair 需求。"""
from __future__ import annotations

import json
import os
from pathlib import Path

import pytest


def _coverage_report_destinations(output_dir: Path) -> dict[str, Path]:
    return {
        "annotate": output_dir / "coverage-annotate",
        "html": output_dir / "coverage-html",
        "json": output_dir / "coverage.json",
        "lcov": output_dir / "coverage.lcov",
        "markdown": output_dir / "coverage.md",
        "markdown-append": output_dir / "coverage-append.md",
        "xml": output_dir / "coverage.xml",
    }


def _redirect_coverage_args(args: list[str], output_dir: Path) -> None:
    destinations = _coverage_report_destinations(output_dir)
    index = 0
    while index < len(args):
        arg = args[index]
        if arg == "--":
            break
        if arg == "--cov-report" and index + 1 < len(args):
            report_arg = args[index + 1]
            option_index = index + 1
        elif arg.startswith("--cov-report="):
            report_arg = arg.partition("=")[2]
            option_index = index
        else:
            index += 1
            continue

        report_type = report_arg.partition(":")[0]
        destination = destinations.get(report_type)
        if destination is not None:
            redirected = f"{report_type}:{destination}"
            if option_index == index:
                args[index] = f"--cov-report={redirected}"
            else:
                args[option_index] = redirected
        index = option_index + 1


def _redirect_coverage_reports(options: object, output_dir: Path) -> None:
    destinations = _coverage_report_destinations(output_dir)
    reports = getattr(options, "cov_report", None)
    if isinstance(reports, dict):
        for report_type in reports:
            if report_type in destinations:
                reports[report_type] = str(destinations[report_type])
        return
    if isinstance(reports, list):
        redirected = []
        for report in reports:
            if not isinstance(report, str):
                redirected.append(report)
                continue
            report_type = report.partition(":")[0]
            destination = destinations.get(report_type)
            redirected.append(f"{report_type}:{destination}" if destination else report)
        options.cov_report = redirected


@pytest.hookimpl(tryfirst=True, hookwrapper=True)
def pytest_load_initial_conftests(
    early_config: pytest.Config,
    parser: pytest.Parser,
    args: list[str],
):
    """在 pytest-cov 建立 controller 前改寫預收集的檔案輸出目的地。"""
    output_dir_raw = os.environ.get("SW_CI_THIN_BUNDLE_PAIR_OUTPUT_DIR")
    if output_dir_raw:
        output_dir = Path(output_dir_raw)
        output_dir.mkdir(parents=True, exist_ok=True)

        _redirect_coverage_args(args, output_dir)
        _redirect_coverage_reports(early_config.known_args_namespace, output_dir)

        ini_config = early_config.inicfg
        if ini_config.get("log_file"):
            ini_config["log_file"] = str(output_dir / "pytest.log")
            ini_cache = getattr(early_config, "_inicache", None)
            if isinstance(ini_cache, dict):
                ini_cache.pop("log_file", None)
    yield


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
