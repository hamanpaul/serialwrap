"""GitHub Actions 的 concurrency：同一 PR 的新推送取消較舊的一輪，其他事件一律不可被取消。

以真實 workflow 的運算式實際求值（不只比對字串）：兩次執行落在同一個群組且 cancel-in-progress 為真，才會取消前一次；
同群組但不取消時，GitHub 只保留一個排隊中的執行，較舊的排隊仍會被取消，所以「不可被取消」的事件必須每次執行各自一個群組。
"""
from __future__ import annotations

import copy
import re
from pathlib import Path
from typing import Any

import pytest
import yaml

pytestmark = [pytest.mark.core_portable, pytest.mark.memory_only]

WORKFLOWS = Path(__file__).resolve().parents[1] / ".github" / "workflows"
# 含自架 COM bench 的 workflow：不得在 workflow 層級設 concurrency，以免新推送取消進行中的實機測試；改逐 job 設定。
JOB_LEVEL = ("tests.yml", "rust.yml", "coverage.yml")
WORKFLOW_LEVEL = ("architecture-html.yml", "docs-site.yml", "package.yml", "policy-check.yml")
# 發布流程任何情況都不得被取消。
NEVER = ("release.yml",)
SELF_HOSTED = {("tests.yml", "windows-com-selfhosted"), ("rust.yml", "rust-windows-com")}


def _load(name: str) -> dict[str, Any]:
    return yaml.safe_load((WORKFLOWS / name).read_text(encoding="utf-8"))


# ---------------------------------------------------------------- 運算式求值（只支援本 repo 用到的語法）


def _context(event: str, *, run: int, pr: int | None = None, action: str | None = None, ref: str = "refs/heads/main", shard: int = 1) -> dict[str, Any]:
    return {
        "github.event_name": event, "github.run_id": run, "github.ref": ref, "github.workflow": "W",
        "github.event.action": action, "github.event.pull_request.number": pr, "matrix.shard": shard,
    }


def _evaluate(expression: str, context: dict[str, Any]) -> Any:
    def name(match: re.Match[str]) -> str:
        token = match.group(0)
        if token.startswith("'") or token == "format":
            return token
        assert token in context, f"運算式用到未列入的 context：{token}"
        return repr(context[token])

    source = re.sub(r"'[^']*'|[A-Za-z_][\w.]*", name, expression).replace("&&", " and ").replace("||", " or ")
    return eval(source, {"__builtins__": {}}, {"format": lambda text, *args: text.format(*args)})  # noqa: S307  只求值 repo 內的 workflow 運算式


def _render(text: Any, context: dict[str, Any]) -> Any:
    if not isinstance(text, str):
        return text
    whole = re.fullmatch(r"\$\{\{(.*)\}\}", text, re.S)
    if whole and text.count("${{") == 1:
        return _evaluate(whole.group(1).strip(), context)
    return re.sub(r"\$\{\{(.*?)\}\}", lambda m: str(_evaluate(m.group(1).strip(), context)), text, flags=re.S)


def _cancels(concurrency: dict[str, Any], older: dict[str, Any], newer: dict[str, Any]) -> bool:
    """newer 進入群組時是否會取消 older（含取消排隊中的 older）。"""
    same = _render(concurrency["group"], older) == _render(concurrency["group"], newer)
    return same and bool(_render(concurrency["cancel-in-progress"], newer))


def _targets(docs: dict[str, dict[str, Any]]) -> list[tuple[str, dict[str, Any]]]:
    """（名稱、concurrency）：workflow 層級各一個；逐 job 的 workflow 則為每個在 hosted runner 執行工作的 job。"""
    found = []
    for name in WORKFLOW_LEVEL:
        assert "concurrency" in docs[name], f"{name} 必須在 workflow 層級設 concurrency"
        found.append((name, docs[name]["concurrency"]))
        assert not any("concurrency" in job for job in docs[name]["jobs"].values()), f"{name} 不必再逐 job 設定"
    for name in JOB_LEVEL:
        assert "concurrency" not in docs[name], f"{name} 不得在 workflow 層級設 concurrency（會取消進行中的 COM bench）"
        for job_name, job in docs[name]["jobs"].items():
            if (name, job_name) in SELF_HOSTED:
                continue
            if "always()" in str(job.get("if", "")):
                # 匯總：被取消的舊一輪仍會跑匯總並判失敗；它不得佔用新一輪的群組，否則會取消新一輪的 job。
                assert "concurrency" not in job, f"{name} 的匯總 {job_name} 不得設 concurrency"
                continue
            assert "concurrency" in job, f"{name} 的 {job_name} 必須設 concurrency"
            found.append((f"{name}:{job_name}", job["concurrency"]))
            if "matrix" in job.get("strategy", {}):
                shards = job["strategy"]["matrix"]["shard"]
                groups = {_render(job["concurrency"]["group"], _context("pull_request", run=1, pr=5, action="synchronize", shard=n)) for n in shards}
                assert len(groups) == len(shards), f"{name}:{job_name} 的各批共用群組會互相取消"
    return found


def _assert_concurrency(docs: dict[str, dict[str, Any]]) -> None:
    assert set(docs) == {*JOB_LEVEL, *WORKFLOW_LEVEL, *NEVER}, f"新的 workflow 必須先決定能不能被取消：{sorted(docs)}"
    for name in NEVER:
        assert "concurrency" not in docs[name] and not any("concurrency" in job for job in docs[name]["jobs"].values()), (
            f"{name} 任何情況都不得被取消")
    targets = _targets(docs)
    for label, concurrency in targets:
        assert set(concurrency) == {"group", "cancel-in-progress"}, (label, concurrency)

        def pull(run: int, pr: int = 5, action: str = "synchronize") -> dict[str, Any]:
            return _context("pull_request", run=run, pr=pr, action=action, ref=f"refs/pull/{pr}/merge")

        for action in ("opened", "synchronize", "reopened"):
            assert _cancels(concurrency, pull(1, action="opened"), pull(2, action=action)), f"{label}：同一 PR 的新一輪（{action}）必須取消舊的一輪"
        assert not _cancels(concurrency, pull(1, pr=5), pull(2, pr=6)), f"{label}：不同 PR 不得互相取消"
        for event, ref in (
            ("push", "refs/heads/main"), ("push", "refs/tags/v1.0.0"), ("workflow_dispatch", "refs/heads/main"),
            ("release", "refs/tags/v1.0.0"), ("schedule", "refs/heads/main"),
        ):
            older, newer = (_context(event, run=run, ref=ref) for run in (1, 2))
            assert _render(concurrency["cancel-in-progress"], newer) is False, f"{label}：{event} 不得取消任何執行"
            # 同群組即使不取消進行中的，也會取消排隊中的：必須各自一個群組。
            assert _render(concurrency["group"], older) != _render(concurrency["group"], newer), f"{label}：{event}（{ref}）的兩次執行不得共用群組"
            assert not _cancels(concurrency, older, pull(3)), f"{label}：PR 不得取消 {event} 的執行"
    # tests.yml 的 labeled 事件只跑 COM job，其餘 job 略過：不得因為加標籤就取消進行中的整套測試。
    for label, concurrency in targets:
        if label.startswith("tests.yml:"):
            older = _context("pull_request", run=1, pr=5, action="synchronize")
            labeled = _context("pull_request", run=2, pr=5, action="labeled")
            assert not _cancels(concurrency, older, labeled), f"{label}：加標籤不得取消進行中的測試"
        # rust.yml 加標籤會以同一個提交重跑全部 job（讓維護者能事後觸發 COM bench）：新的一輪取代舊的，不重複占用名額。
        elif label.startswith("rust.yml:"):
            older = _context("pull_request", run=1, pr=5, action="synchronize")
            labeled = _context("pull_request", run=2, pr=5, action="labeled")
            assert _cancels(concurrency, older, labeled), f"{label}：加標籤觸發的重跑必須取代舊的一輪"
    # 不同 job／workflow 的群組不得相同，否則同一輪的 job 會互相取消。
    context = _context("pull_request", run=1, pr=5, action="synchronize")
    groups = []
    for label, concurrency in targets:
        groups.append(_render(concurrency["group"], {**context, "github.workflow": label.split(":")[0]}))
    assert len(set(groups)) == len(groups), sorted(groups)
    bench = docs["rust.yml"]["jobs"]["rust-windows-com"]["concurrency"]
    assert bench == {"group": "windows-com-bench", "cancel-in-progress": False}, "COM bench 共用實機，只能排隊，不得取消進行中的執行"
    assert "concurrency" not in docs["tests.yml"]["jobs"]["windows-com-selfhosted"]


def _documents() -> dict[str, dict[str, Any]]:
    return {path.name: _load(path.name) for path in sorted(WORKFLOWS.glob("*.y*ml"))}


def test_new_push_cancels_only_older_runs_of_the_same_pull_request():
    _assert_concurrency(_documents())


def _job(docs, name, job):
    return docs[name]["jobs"][job]


def _drop_shard_concurrency(docs):
    del _job(docs, "tests.yml", "pytest-shard")["concurrency"]


def _always_cancel(docs):
    _job(docs, "tests.yml", "pytest-shard")["concurrency"]["cancel-in-progress"] = True


def _never_cancel(docs):
    _job(docs, "tests.yml", "pytest-windows-shard")["concurrency"]["cancel-in-progress"] = False


def _group_by_ref(docs):
    """push 到同一個 ref 的兩次執行共用群組：排隊中的那次會被取消。"""
    _job(docs, "rust.yml", "rust-linux-cargo")["concurrency"]["group"] = "cargo-${{ github.event.pull_request.number || github.ref }}"


def _shards_share_a_group(docs):
    concurrency = _job(docs, "rust.yml", "rust-linux-blackbox")["concurrency"]
    concurrency["group"] = concurrency["group"].replace("${{ matrix.shard }}-", "")


def _jobs_share_a_group(docs):
    _job(docs, "tests.yml", "pytest-re2-shard")["concurrency"]["group"] = _job(docs, "tests.yml", "pytest-shard")["concurrency"]["group"]


def _summary_joins_a_group(docs):
    _job(docs, "tests.yml", "pytest")["concurrency"] = copy.deepcopy(_job(docs, "tests.yml", "pytest-re2-shard")["concurrency"])


def _workflow_level_in_tests(docs):
    docs["tests.yml"]["concurrency"] = copy.deepcopy(docs["package.yml"]["concurrency"])


def _release_becomes_cancellable(docs):
    docs["release.yml"]["concurrency"] = copy.deepcopy(docs["package.yml"]["concurrency"])


def _label_cancels_tests(docs):
    concurrency = _job(docs, "tests.yml", "pytest-shard")["concurrency"]
    concurrency["group"] = concurrency["group"].replace("github.event.action != 'labeled' && ", "")


def _bench_cancellable(docs):
    _job(docs, "rust.yml", "rust-windows-com")["concurrency"]["cancel-in-progress"] = True


def _policy_without_concurrency(docs):
    del docs["policy-check.yml"]["concurrency"]


def _unclassified_workflow(docs):
    docs["new.yml"] = {"jobs": {}}


@pytest.mark.parametrize(
    "mutation",
    [
        _drop_shard_concurrency, _always_cancel, _never_cancel, _group_by_ref, _shards_share_a_group, _jobs_share_a_group,
        _summary_joins_a_group, _workflow_level_in_tests, _release_becomes_cancellable, _label_cancels_tests, _bench_cancellable,
        _policy_without_concurrency, _unclassified_workflow,
    ],
    ids=lambda fn: fn.__name__.strip("_"),
)
def test_concurrency_rules_reject_mutation(mutation):
    docs = _documents()
    before = copy.deepcopy(docs)
    mutation(docs)
    assert docs != before, f"{mutation.__name__} 沒有實際改動，破壞無效"
    with pytest.raises(AssertionError):
        _assert_concurrency(docs)
