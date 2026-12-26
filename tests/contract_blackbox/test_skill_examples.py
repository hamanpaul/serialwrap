"""SKILL.md 背景執行範例照貼可用（issue 273）：命令取自文件原文，經真 CLI 與 daemon 送到假板 shell 執行。

只替換兩處：板端路徑 ``/tmp/sw-job`` 換成測試目錄（假板 shell 在本機執行）、示範工作 ``sleep 5`` 換成 ``sleep 3``。
stdlib-only，不得 import sw_core／serialwrap／serialwrapd。
"""
from __future__ import annotations

import shlex

import pytest

from bb_harness import repo_root

pytestmark = [pytest.mark.posix_only, pytest.mark.posix_pty, pytest.mark.process_rpc]

SKILL = repo_root() / "sw_core" / "assets" / "skill" / "SKILL.md"


def _examples() -> dict[str, list[str]]:
    text = SKILL.read_text(encoding="utf-8")
    block = text.split("## `cmd submit` 的期限語意", 1)[1].split("### `--completion-regex`", 1)[0]
    argvs = [shlex.split(line) for line in block.splitlines() if line.strip().startswith("serialwrap cmd submit")]
    kinds = {
        "probe": lambda c: c == "command -v setsid",
        "clear": lambda c: c.startswith(": > "),
        "setsid": lambda c: c.startswith("setsid sh -c "),
        "trap": lambda c: c.startswith("sh -c "),
        "poll": lambda c: c.startswith("if [ -s "),
    }
    found = {name: [a[1:] for a in argvs if match(a[-1])] for name, match in kinds.items()}
    assert {name: len(v) for name, v in found.items()} == dict.fromkeys(kinds, 1), argvs
    return {name: v[0] for name, v in found.items()}


@pytest.mark.parametrize("launch", ["setsid", "trap"])
def test_skill_background_examples_run_as_written(sw_env, shell_target, tmp_path, launch: str) -> None:
    sw_env.start(targets={"COM0": shell_target})
    sw_env.wait_state("COM0", "READY", timeout=30)
    examples = _examples()

    def submit(name: str) -> str:
        argv = list(examples[name])
        argv[-1] = argv[-1].replace("/tmp/sw-job", str(tmp_path / "sw-job")).replace("sleep 5", "sleep 3")
        reply = sw_env.cli(*argv)
        assert reply.exit == 0 and reply.json and reply.json["ok"] is True, reply
        record: dict = {}

        def finished() -> bool:
            record.update(sw_env.cli("cmd", "status", "--cmd-id", reply.json["cmd_id"]).json["command"])
            return record["status"] not in ("accepted", "running")

        sw_env.wait_until(finished, timeout=30)
        assert record["status"] == "done", record
        return (record["stdout"].splitlines() or [""])[0].strip()   # 後面可能有 shell 的「[1]+ Done …」

    assert submit("probe").endswith("setsid")
    submit("clear")
    submit(launch)
    assert submit("poll") == "running", "啟動命令要立即返回，工作仍在背景執行"
    sw_env.wait_until(lambda: submit("poll") == "0", timeout=30)
