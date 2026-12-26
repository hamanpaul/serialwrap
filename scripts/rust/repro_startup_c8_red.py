#!/usr/bin/env python3
"""在工作樹 target 暫存來源重現 C8 紅燈；不切分支、不修改目前產品碼。"""
from pathlib import Path
import os
import subprocess
import tempfile

BASE = "b365695cc"
TESTS = "5798f3ba4"
REPO = Path(__file__).resolve().parents[2]


def main():
    (REPO / "target").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="c8-red-", dir=REPO / "target") as directory:
        source = Path(directory)
        # git archive 不含 .git，這是一次性的來源快照，不是另一個 worktree。
        archive = source / "baseline.tar"
        with archive.open("wb") as stream:
            subprocess.run(["git", "archive", BASE], cwd=REPO, stdout=stream, check=True)
        subprocess.run(["tar", "-xf", str(archive), "-C", str(source)], check=True)
        archive.unlink()
        for relative in [
            "crates/sw-cli/tests/startup_c8.rs",
            "crates/sw-cli/tests/support/mod.rs",
            "crates/sw-pal/src/fakes/rpc.rs",
        ]:
            contents = subprocess.check_output(["git", "show", f"{TESTS}:{relative}"], cwd=REPO)
            if relative.endswith("support/mod.rs"):
                # 基線尚無 DigestStamp；這個 override 只為候選快取提供身分，紅燈基線不需要。
                start = contents.index(b"    fn digest_stamp(")
                end = contents.index(b"    fn read(&self", start)
                contents = contents[:start] + contents[end:]
            (source / relative).write_bytes(contents)
        print(f"產品基線={BASE}；唯測試支援={TESTS}（上述三檔、移除 digest_stamp override）", flush=True)
        command = ["/home/paul_chen/b-log/rust-refactor/exec/v053/bin/light-slot",
                   "cargo", "test", "--locked", "-p", "sw-cli", "--features", "test-fakes",
                   "--test", "startup_c8", "--", "--nocapture"]
        result = subprocess.run(command, cwd=source, env=os.environ.copy())
        # 如實保留 Cargo 紅燈 exit status；編譯錯誤也不轉成通過。
        return result.returncode


if __name__ == "__main__":
    raise SystemExit(main())
