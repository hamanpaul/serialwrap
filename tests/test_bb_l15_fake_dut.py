"""`bb_l15` 假 DUT 的傳檔命令解析（純函式，不啟動 daemon，也不需要 PTY）。

傳檔命令的結尾會印出結果標記，寫法依版本不同：Python 與 0.5.2 以前只在成功時印，Rust 0.5.3 起成敗都印。假 DUT 只能去掉
結尾的這一段；檔名可以含有 `;`、`&&`，甚至與標記相同的文字。讀 checksum 的命令 Rust 0.5.3 起另有寫法：從 stdin 讀，digest
印在這次傳輸專屬的兩個標記中間。
"""

from __future__ import annotations

import base64
import hashlib
import shlex
import sys
from pathlib import Path

import pytest

CONTRACT_DIR = Path(__file__).resolve().parent / "contract_blackbox"

# `bb_l15` 在模組層載入 POSIX 專用模組（pty 等），原生 Windows 匯入不了。
pytestmark = [pytest.mark.posix_only, pytest.mark.memory_only]

DATA = b"fake-dut"

#: 結尾印出結果標記的兩種寫法。
TRAILERS = {
    "python": " && printf '%s\\n' 'SW_XFER_{stage}_'$((6*7))",
    "rust-0.5.3": " && : end; echo 'SW_XFER_{stage}_'$((42+$?))",
}

NAMES = ["/tmp/plain", "/tmp/a; printf b", "/tmp/a && b", "/tmp/c" + TRAILERS["python"].format(stage="MD5")]


def _bb_l15():
    if str(CONTRACT_DIR) not in sys.path:
        sys.path.insert(0, str(CONTRACT_DIR))
    import bb_l15

    return bb_l15


@pytest.mark.parametrize("trailer", TRAILERS.values(), ids=TRAILERS.keys())
@pytest.mark.parametrize("name", NAMES, ids=["plain", "semicolon", "and", "same-as-mark"])
def test_file_name_is_not_cut_at_the_result_mark(tmp_path: Path, trailer: str, name: str) -> None:
    bb = _bb_l15()
    files: dict[str, bytes] = {}

    def run(body: str, stage: str) -> bytes:
        output, hold = bb._target_command(body + trailer.format(stage=stage), files, tmp_path)
        assert not hold
        return output

    quoted = shlex.quote(name)
    payload = base64.b64encode(DATA).decode("ascii")
    for op, content in ((">", DATA), (">>", DATA * 2)):
        assert run(f"printf '%s' {payload} | base64 -d {op} {quoted}", "CHUNK") == b"SW_XFER_CHUNK_42\r\n"
        assert files == {name: content}
    digest = hashlib.md5(DATA * 2).hexdigest()
    assert run(f"md5sum {quoted}", "MD5") == f"{digest}  {name}\r\nSW_XFER_MD5_42\r\n".encode()
    marked = (
        "(set -f +ex; command unset IFS; printf SW'_ft-0123abcd=%b=ft-0123abcd\\n' "
        f"$(md5sum < {quoted}; printf ' \\\\nSW_XFER_MD5_%s\\\\n' $((42+$?))))"
    )
    fields = (digest, "-", "\r\nSW_XFER_MD5_42\r\n")
    expected = "".join(f"SW_ft-0123abcd={field}=ft-0123abcd\r\n" for field in fields).encode()
    assert bb._target_command(marked, files, tmp_path) == (expected, False)
    assert run(f"mv {quoted} /tmp/moved", "MV") == b"SW_XFER_MV_42\r\n"
    assert files == {"/tmp/moved": DATA * 2}
    assert run(f"mv /tmp/moved {quoted}", "MV") == b"SW_XFER_MV_42\r\n"
    assert files == {name: DATA * 2}
    assert run(f"rm -f {quoted}", "CLEANUP") == b"SW_XFER_CLEANUP_42\r\n"
    assert files == {}
