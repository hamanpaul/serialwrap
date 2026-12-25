"""state.json 雙 artifact 交叉讀寫（P5-T15）：受測 artifact 寫出的 state.json 由 Python 基線讀回（rollback 驗證）。

- `test_harness_smoke`（Step 0）：harness 本身可用（start_daemon → COM0 READY → stop()==0）。
- `test_rust_written_state_is_loaded_by_python`：受測 artifact 釋放 COM0 後停機，state.json 位元組格式
  （尾端換行、5 個 key 依序）與 Python 相同；換成 Python 基線沿用同一組目錄後 COM0 還原為 RELEASED。

Rust 輪（SERIALWRAP_DAEMON_EXE 指向 Rust serialwrapd）於 Task 19 daemon_main 落地前預期紅燈（daemon 啟動即結束）。
"""
from __future__ import annotations

import json
import os

import pytest

pytestmark = [
    pytest.mark.posix_pty,
    pytest.mark.process_rpc,
    pytest.mark.skipif(os.name != "posix", reason="需要 POSIX PTY（FakeTarget）"),
]


def _state_files(d):
    """狀態目錄中與 state.json 有關的檔案（備份、暫存檔都算）；daemon 的記錄檔（issue 171）與 0.5.3 D2 的落地檔目錄
    `spool/`（background capture 與大輸出的落地檔，與 state.json 無關）不算。`spool` 只在是真正的目錄時才排除。"""
    return sorted(
        p.name
        for p in d.state_dir.iterdir()
        if not p.name.startswith("serialwrapd.log") and not (p.name == "spool" and p.is_dir() and not p.is_symlink())
    )


def test_harness_smoke(slice21_daemon_factory, artifact_identity, tmp_path):
    d = slice21_daemon_factory(tmp_path / "smoke")
    s = d.wait_state("COM0", "READY")
    assert s["com"] == "COM0"
    assert d.stop() == 0
    assert artifact_identity["daemon"] == d.daemon_cmd


def test_rust_written_state_is_loaded_by_python(slice21_daemon_factory, python_daemon_exe, tmp_path):
    d = slice21_daemon_factory(tmp_path / "a")                       # 受測 artifact（Rust 或 Python）
    d.wait_state("COM0", "READY")
    d.sw("device", "release", "--selector", "COM0", "--source", "agent:t", "--reason", "x")
    d.stop()
    raw = (d.state_dir / "state.json").read_bytes()
    assert raw.endswith(b"\n")
    assert list(json.loads(raw)) == ["aliases", "bindings", "profile_detected", "profile_pins", "released"]
    p = slice21_daemon_factory(tmp_path / "a", daemon=python_daemon_exe, reuse_dirs=True)   # 換成 Python 基線讀同一份
    s = p.wait_state("COM0", "RELEASED", timeout=10)
    assert s["released_by"] == "agent:t" and s["released_reason"] == "x"


CANONICAL_EMPTY = b'{"aliases":{},"bindings":{},"profile_detected":{},"profile_pins":{},"released":{}}\n'


def test_aliases_not_dict_fails_startup_like_python(slice21_daemon_factory, tmp_path):
    """#12（KEEP-fail）：aliases 列無法 dict(v) → 啟動即失敗；golden 取自 Python 基線實測（rc 1、traceback）。"""
    from harness import DaemonStartError, prepare_root

    body = b'{"aliases":{"x":1}}'
    root = prepare_root(tmp_path / "bad-alias", state_json=body)
    with pytest.raises(DaemonStartError) as ei:
        slice21_daemon_factory(root, reuse_dirs=True)
    lines = ei.value.stderr.splitlines()
    assert ei.value.rc == 1
    assert lines[0] == "Traceback (most recent call last):"
    assert lines[-1] == "TypeError: 'int' object is not iterable"
    assert (root / "state" / "state.json").read_bytes() == body          # 崩潰於 _save_state 之前：原檔不動
    assert not (root / "state" / "state.json.corrupt").exists()


def test_non_dict_json_not_backed_up(slice21_daemon_factory, tmp_path):
    """#95：合法 JSON 但非 object → 以空狀態啟動、不產生備份；啟動後重寫為 5 個 key（#13）。"""
    from harness import prepare_root

    root = prepare_root(tmp_path / "list", state_json=b"[1,2]")
    d = slice21_daemon_factory(root, reuse_dirs=True)
    d.wait_state("COM0", "READY")
    assert _state_files(d) == ["state.json"]
    obj = json.loads((d.state_dir / "state.json").read_bytes())
    assert list(obj) == ["aliases", "bindings", "profile_detected", "profile_pins", "released"]
    assert obj["released"] == {} and obj["bindings"] == {}


def test_startup_always_rewrites_state_json(slice21_daemon_factory, tmp_path):
    """#13：啟動完成 init 後一律寫回 state.json（即使內容相同，mtime 前進）。"""
    from harness import prepare_root

    root = prepare_root(tmp_path / "touch", state_json=CANONICAL_EMPTY)
    sp = root / "state" / "state.json"
    os.utime(sp, ns=(1_000_000_000, 1_000_000_000))
    d = slice21_daemon_factory(root, reuse_dirs=True)
    assert sp.stat().st_mtime_ns > 1_000_000_000
    d.wait_state("COM0", "READY")
    assert sp.read_bytes().endswith(b"\n")


_SURROGATE_ROW = {"by_id": "/s/by-id/usb-X", "released_by": "agent:a", "released_at": "2026-10-28T00:00:00+00:00",
                  "reason": "\ud800"}


@pytest.mark.parametrize("form", ["surrogatepass_bytes", "json_escape"])
def test_lone_surrogate_in_persisted_row_fails_startup_like_python(slice21_daemon_factory, python_daemon_exe,
                                                                   tmp_path, form):
    """審查 d2d29a6_7af6567 47c7b25 #1：released 列含孤立 surrogate。

    Python `json.loads(bytes)` 以 surrogatepass 載入成功，`__init__` 尾端 `_save_state` 以 UTF-8 文字模式寫檔時拋
    `UnicodeEncodeError` → rc 1、原檔不動、無 `.corrupt`（fail closed，不得丟掉 RELEASED 後 attach）。

    錯誤位置依 BC-18 計算（2026-12-02 擁有者決定）：受測 artifact 的 alias 列多出 `source` 欄（YAML target 列
    `source:"yaml"`、自動列 `source:"automatic"`），這些欄位依 sort_keys 落在 `released` 之前，位置因此後移。
    預期位置＝Python 參考位置＋受測 artifact 在 aliases 區段插入的 `,"source":"<值>"` 位元組數；Python artifact
    不寫 `source`，插入數為 0，預期即 Python 參考位置。
    """
    from harness import DaemonStartError, prepare_root

    obj = {"released": {"t:COM9": _SURROGATE_ROW}}
    if form == "json_escape":
        body = json.dumps(obj).encode("ascii")
    else:
        body = json.dumps(obj, ensure_ascii=False).encode("utf-8", "surrogatepass")
    # 位置取決於 Python 存檔內容（含自動建立的 alias 列）：以同一輸入實跑 Python 基線取得末行作為對照。
    ref_root = prepare_root(tmp_path / f"ref-{form}", state_json=body)
    with pytest.raises(DaemonStartError) as ref:
        slice21_daemon_factory(ref_root, daemon=python_daemon_exe, reuse_dirs=True)
    python_line = ref.value.stderr.splitlines()[-1]
    prefix = "UnicodeEncodeError: 'utf-8' codec can't encode character '\\ud800' in position "
    suffix = ": surrogates not allowed"
    assert python_line.startswith(prefix)
    assert python_line.endswith(suffix)
    python_position = int(python_line[len(prefix):-len(suffix)])
    # BC-18 插入的位元組數：同一輸入只把 reason 換成可寫的單一字元，讓受測 artifact 實際寫出 state.json，
    # 逐列加總 aliases 區段的 `source` 欄（列內鍵依 sort_keys 排序、緊湊分隔，每欄恰為 `,"source":"<值>"`）。
    probe_obj = {"released": {"t:COM9": {**_SURROGATE_ROW, "reason": "X"}}}
    probe_root = prepare_root(tmp_path / f"probe-{form}", state_json=json.dumps(probe_obj).encode("ascii"))
    probe = slice21_daemon_factory(probe_root, reuse_dirs=True)
    probe.wait_state("COM0", "READY")
    assert probe.stop() == 0
    probe_aliases = json.loads((probe_root / "state" / "state.json").read_bytes())["aliases"]
    sources = [row["source"] for row in probe_aliases.values() if "source" in row]
    assert set(sources) <= {"automatic", "session", "yaml"}, sources
    bc18_inserted = sum(len(f',"source":{json.dumps(source)}') for source in sources)
    expected = f"{prefix}{python_position + bc18_inserted}{suffix}"
    root = prepare_root(tmp_path / f"sur-{form}", state_json=body)
    with pytest.raises(DaemonStartError) as ei:
        slice21_daemon_factory(root, reuse_dirs=True)
    lines = ei.value.stderr.splitlines()
    assert ei.value.rc == 1
    assert lines[0] == "Traceback (most recent call last):"
    assert lines[-1] == expected
    assert (root / "state" / "state.json").read_bytes() == body
    assert not (root / "state" / "state.json.corrupt").exists()


@pytest.mark.parametrize("form", ["surrogatepass_bytes", "json_escape"])
def test_lone_surrogate_in_unknown_key_starts_normally(slice21_daemon_factory, tmp_path, form):
    """同上：孤立 surrogate 只在未知鍵時，存檔丟棄未知鍵 → 正常啟動、無 `.corrupt`、重寫為 5 個 key。"""
    from harness import prepare_root

    obj = {"zz": "\ud800", "aliases": {}}
    if form == "json_escape":
        body = json.dumps(obj).encode("ascii")
    else:
        body = json.dumps(obj, ensure_ascii=False).encode("utf-8", "surrogatepass")
    root = prepare_root(tmp_path / f"unk-{form}", state_json=body)
    d = slice21_daemon_factory(root, reuse_dirs=True)
    d.wait_state("COM0", "READY")
    assert _state_files(d) == ["state.json"]
    out = json.loads((d.state_dir / "state.json").read_bytes())
    assert list(out) == ["aliases", "bindings", "profile_detected", "profile_pins", "released"]


def test_release_persist_oserror_message_like_python(slice21_daemon_factory, tmp_path):
    """審查 3afdc4f #4／d2d29a6_7af6567 F115：release 存檔前暫停點的 OSError → `EXCEPTION`，message 為 Python `str(OSError)`
    （`[Errno 20] Not a directory: '/dev/null/x'`），不得輸出 Rust Debug 結構；session 照常 RELEASED、state.json 的 released 為空。"""
    from harness import prepare_root

    root = prepare_root(tmp_path / "pause-oserror")
    d = slice21_daemon_factory(root, extra_env={"SERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVE": "/dev/null/x"})
    d.wait_state("COM0", "READY")
    r = d.rpc("device.release", {"selector": "COM0"})
    assert r.get("ok") is False and r.get("error_code") == "EXCEPTION", r
    assert r.get("message") == "[Errno 20] Not a directory: '/dev/null/x'", r
    d.wait_state("COM0", "RELEASED")
    assert json.loads((d.state_dir / "state.json").read_bytes())["released"] == {}
