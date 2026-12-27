"""win-runner.sh 的 Windows 測試資料 staging 必須涵蓋 v053 體積測試在執行期讀取的檔案。

`crates/sw-proto/tests/regex_no_unicode_classes.rs` 在執行期掃描資料根（`SW_TEST_DATA_DIR`）下全部
`crates/**/*.rs`；sw-proto lib 測試（`pyre::unicode_name_tests`）在執行期讀 `unicode_names.tsv`（不得內嵌，
否則「執行檔不含 .tsv」的特徵檢查會被測試執行檔自己污染）。Windows 交叉執行時資料根是 win-runner 的
staging，缺檔就會失敗。

以 PATH 上的假 cmd.exe／wslpath／fsutil.exe 驅動 win-runner.sh；假的測試執行檔是 shell script，
只把 staging 內容列進清單。不啟動任何 Windows 程式，也不需要 WSL interop。
"""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
RUNNER = ROOT / "scripts/rust/win-runner.sh"
TSV = "crates/sw-proto/src/pyre/unicode_names.tsv"

pytestmark = [pytest.mark.posix_only, pytest.mark.process_rpc]
needs_bash = pytest.mark.skipif(shutil.which("bash") is None, reason="需要 bash")

FAKE_CMD = r"""#!/usr/bin/env bash
if [[ "$*" == *LOCALAPPDATA* ]]; then
  printf 'C:\\Users\\fake\\AppData\\Local\r\n'
fi
exit 0
"""

# wslpath -u <LOCALAPPDATA> → 假的 LOCALAPPDATA 目錄；wslpath -w <路徑> 原樣回傳（只供 fsutil 參數使用）。
FAKE_WSLPATH = r"""#!/usr/bin/env bash
if [[ "$1" == -u ]]; then
  echo "$FAKE_DIR/lad"
else
  echo "$2"
fi
"""

# 假的測試執行檔：列出 staging 資料根下的所有檔案（相對路徑），並記下收到的配對路徑設定與執行位置。
FAKE_EXE = r"""#!/usr/bin/env bash
printf '%s\n' "${SW_TEST_SHARE_PAIR_DIR-<unset>}" "$PWD" "${WSLENV-}" "${entry-<unset>}" > "$FAKE_DIR/pair_env.txt"
cd "$SW_TEST_DATA_DIR" || exit 97
find . -type f -printf '%P\n' | sort > "$FAKE_DIR/staged.txt"
"""


def _scanned_rust_sources() -> set[str]:
    """與 regex_no_unicode_classes.rs 的 `rust_files` 相同的走訪：略過 `target` 與點開頭的目錄。"""
    found: set[str] = set()
    for directory, subdirs, files in os.walk(ROOT / "crates"):
        subdirs[:] = [name for name in subdirs if name != "target" and not name.startswith(".")]
        for name in files:
            if name.endswith(".rs"):
                found.add((Path(directory) / name).relative_to(ROOT).as_posix())
    return found


def _staged(
    tmp_path: Path, exe_name: str, share_pair: bool = False, *, lifecycle: bool = False, **extra: str
) -> set[str]:
    bindir = tmp_path / "bin"
    bindir.mkdir()
    for name, body in {"cmd.exe": FAKE_CMD, "wslpath": FAKE_WSLPATH, "fsutil.exe": "#!/usr/bin/env bash\nexit 0\n"}.items():
        path = bindir / name
        path.write_text(body, encoding="utf-8")
        path.chmod(0o755)
    (tmp_path / "lad").mkdir()
    exe = tmp_path / exe_name
    body = FAKE_EXE
    if share_pair:
        pair = tmp_path / "artifact-triple/debug"
        pair.mkdir(parents=True)
        for name in ("serialwrap.exe", "serialwrap-share-client.exe"):
            (pair / name).write_text(name, encoding="utf-8")
        cargo = bindir / "cargo"
        cargo.write_text("#!/usr/bin/env python3\nimport json, os\nfrom pathlib import Path\np = Path(os.environ['FAKE_DIR']) / 'artifact-triple/debug'\nfor name in ('serialwrap', 'serialwrap-share-client'):\n print(json.dumps({'reason':'compiler-artifact','target':{'name':name,'kind':['bin']},'executable':str(p / (name + '.exe'))}))\n", encoding="utf-8")
        cargo.chmod(0o755)
        body = "#!/usr/bin/env bash\nfor name in serialwrap.exe serialwrap-share-client.exe; do\n test -f \"$name\" || exit 96\n test \"$(cat \"$name\")\" = \"$name\" || exit 95\ndone\n" + FAKE_EXE
    if lifecycle:
        # 只列印自己的 staging；假 .exe 都是文字資料，絕不啟動 Windows 程式。
        body += '\nfind "$(dirname "$SW_TEST_DATA_DIR")" -maxdepth 1 -type f -printf "%f\\n" | sort > "$FAKE_DIR/binaries.txt"\n'
    exe.write_text(body, encoding="utf-8")
    exe.chmod(0o755)
    clean = [p for p in os.environ["PATH"].split(":") if not p.startswith("/mnt/")]
    env = {key: value for key, value in os.environ.items() if not key.startswith(("SW_WIN_", "SW_TEST_"))}
    env.update(PATH=":".join([str(bindir), *clean]), FAKE_DIR=str(tmp_path), SW_WIN_PROBE_DELAYS="0 0 0", **extra)
    if lifecycle:
        products = tmp_path / "formal-products"
        products.mkdir()
        for name in ("serialwrap.exe", "serialwrapd.exe"):
            (products / name).write_text("同一提交的正式產物", encoding="utf-8")
        env["SW_WIN_LIFECYCLE_FILES"] = ":".join(str(products / n) for n in ("serialwrap.exe", "serialwrapd.exe"))
    assert shutil.which("cmd.exe", path=env["PATH"]) == str(bindir / "cmd.exe")
    out = subprocess.run(
        ["bash", str(RUNNER), str(exe)], text=True, capture_output=True, env=env, check=False, timeout=300
    )
    assert out.returncode == 0, out.stdout[-2000:] + out.stderr[-2000:]
    listing = tmp_path / "staged.txt"
    assert listing.is_file(), out.stderr[-2000:]
    staged = set(listing.read_text(encoding="utf-8").splitlines())
    # 預設清單仍在（以既有項目抽查），新增的搬移不得取代既有資料。
    assert "contracts/wal_meta_events.schema.json" in staged and "VERSION" in staged
    # staging 用完即刪（SW_WIN_KEEP 未設）。
    assert not any((tmp_path / "lad" / "Temp" / "sw-rust-test").iterdir())
    return staged


@needs_bash
def test_runner_stages_every_scanned_rust_source_for_the_regex_scan(tmp_path: Path) -> None:
    staged = _staged(tmp_path, "regex_no_unicode_classes-0123456789abcdef.exe")
    expected = _scanned_rust_sources()
    assert len(expected) > 100, "crates/ 底下的 Rust 原始碼數量異常"
    missing = sorted(expected - staged)
    assert not missing, f"regex 掃描測試需要的 Rust 原始碼未搬進 staging（{len(missing)} 個）：{missing[:10]}"


@needs_bash
def test_runner_stages_the_unicode_name_table_for_the_sw_proto_lib_tests(tmp_path: Path) -> None:
    staged = _staged(tmp_path, "sw_proto-0123456789abcdef.exe")
    assert TSV in staged, f"sw-proto lib 測試在執行期讀 {TSV}，staging 缺少此檔"
    assert (tmp_path / "staged.txt").is_file()


@needs_bash
def test_share_connect_stages_cargo_reported_pair_without_windows_cargo(tmp_path: Path) -> None:
    """建置在 WSL 端完成；staging 只帶 Cargo 回報的配對入口，Windows 不需 Cargo。

    外層 WSLENV 殘留同名項目（任何旗標、任意重複）時，仍只能以一筆 `/p` 轉送；其他項目原樣保留。
    """
    unrelated = ["KEEP_A/p", "SW_TEST_SHARE_PAIR_DIR_OLD/w", "KEEP_B"]
    inherited = [unrelated[0], "SW_TEST_SHARE_PAIR_DIR", unrelated[1], "SW_TEST_SHARE_PAIR_DIR/w", unrelated[2]]
    _staged(tmp_path, "share_connect-0123456789abcdef.exe", share_pair=True, entry="fixture", WSLENV=":".join(inherited))
    pair, cwd, wslenv, caller_entry = (tmp_path / "pair_env.txt").read_text(encoding="utf-8").splitlines()
    assert pair == cwd, "runner 必須把本次 staging 明確傳給測試；沒有設定時測試會改由 Cargo 建置"
    entries = wslenv.split(":")
    forwarded = [entry for entry in entries if entry.split("/")[0] == "SW_TEST_SHARE_PAIR_DIR"]
    assert forwarded == ["SW_TEST_SHARE_PAIR_DIR/p"], "配對路徑必須轉成 Windows 路徑後送達"
    assert [entry for entry in entries if entry in unrelated] == unrelated, "無關的外層轉送項目不得更動"
    assert caller_entry == "fixture", "runner 的迴圈變數不得改寫呼叫者匯出的同名環境變數"


@needs_bash
def test_runner_does_not_pass_a_share_pair_to_other_executables(tmp_path: Path) -> None:
    """外層殘留的設定（變數值與 WSLENV 項目）不得流入沒有配對產物的測試執行檔。"""
    unrelated = ["KEEP_A/p", "KEEP_B"]
    inherited = ["SW_TEST_SHARE_PAIR_DIR", unrelated[0], "SW_TEST_SHARE_PAIR_DIR/p", unrelated[1]]
    _staged(
        tmp_path, "endpoint_resolve-0123456789abcdef.exe", SW_TEST_SHARE_PAIR_DIR="/stale", WSLENV=":".join(inherited)
    )
    pair, _, wslenv, _ = (tmp_path / "pair_env.txt").read_text(encoding="utf-8").splitlines()
    assert pair == "<unset>"
    assert "SW_TEST_SHARE_PAIR_DIR" not in wslenv
    assert [entry for entry in wslenv.split(":") if entry in unrelated] == unrelated, "無關的外層轉送項目不得更動"


@needs_bash
def test_runner_stages_both_formal_binaries_for_windows_lifecycle(tmp_path: Path) -> None:
    _staged(tmp_path, "windows_lifecycle-0123456789abcdef.exe", lifecycle=True)
    assert {"serialwrap.exe", "serialwrapd.exe"} <= set((tmp_path / "binaries.txt").read_text().splitlines())
