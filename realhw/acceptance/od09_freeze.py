"""OD-09 延後項凍結工具與候選長跑開跑登記（P2-T16）。

本模組是 `longrun_acceptance.yaml` 延後項（`resources`、`min_effective_load`、`comparison_uncertainty`）的唯一寫入者。
門檻判定仍由 `realhw/acceptance/gate.py` 負責，本模組不修改 gate 的判定邏輯，只寫入
`thresholds.<key>.per_platform.<os>.<field>` 與凍結紀錄欄位。

子命令（`python3 -m realhw.acceptance.od09_freeze`）：
  stats             由單一平台的 24 h 基線 case 目錄（OD-94）計算統計，並執行基線違規檢查
  propose           依固定公式由兩平台基線統計產生凍結提案
  freeze            一次凍結兩平台延後項，改寫門檻檔並附加 owner-decisions addenda
  check             檢查門檻檔於指定 run 起點是否已凍結且欄位完整
  init-candidate-ledger 一次性複製 OD-109 歷史並排他建立完整檢查點
  register-candidate 候選長跑開跑前登記（append-only ledger）；未凍結者拒絕

本模組可 import yaml 與 `realhw.acceptance.gate`；不得 import 後續階段的模組，也不得讀取後續階段才產生的證據清單。

候選 ledger 的 SHA-256 與筆數是呼叫端確認的完整帳本檢查點，不是歷史前綴。registration 可使用檢查點 JSON 檔或
明確 SHA／筆數，在持鎖時驗證整份 ledger 與檢查點相符後才追加；等待鎖期間 ledger inode 必須穩定，檢查點若前進則
須以舊檢查點涵蓋的完整前綴證明連續。檢查點檔模式會原子更新檢查點。正式帳本位置與
檢查點保存由 T6／T14B 從 checkout 外的 manifest 或 run context 提供，本模組不決定位置。帳本、sidecar 鎖、檢查點與
暫存檔都必須位於非連結路徑，且是 `st_nlink == 1` 的獨立一般檔案。偵測到符號連結、Windows reparse point、硬連結、
inode 替換或父目錄身分變更時一律拒收。帳本檔名以 `.ndjson` 結尾，sidecar 鎖為 `<ledger>.lock`，
檢查點檔名以 `.od09-checkpoint.json` 結尾；路徑輸入名稱與 resolve 後名稱都須符合規則，後綴以 casefold 比對。
檢查點原子更新使用同目錄內唯一且以 `.tmp` 結尾的 O_EXCL 暫存檔，只以 `os.replace` 取代檢查點本身。
本工具防護合作呼叫併發登記、意外損壞／回退、路徑別名與崩潰窗口；不防有帳本目錄寫入權且刻意抓時機操作的攻擊者，包含持鎖期間鎖檔 ABA、最後驗證後替換 tmp、或閒置時成對換回舊 ledger／檢查點。未簽章檢查點與目錄內鎖無法抵抗能直接改寫帳本的攻擊者；防線是 T6／T14B 提供的 checkout 外可信 run context 檢查點，以及 T14 evidence index 只增檢查與 hosted 端重驗。
路徑 API 的最後一次身分核對與系統呼叫之間仍有短暫 TOCTOU 窗口；完整封閉父目錄替換需 dirfd／openat 等目錄 handle 操作，Windows 沒有完全等價的 Python 介面，本模組以逐階 lstat 與操作前後快照拒收可觀測變更。
"""

from __future__ import annotations

import argparse
import contextlib
import copy
import datetime as dt
import hashlib
import importlib.util
import json
import math
import os
import secrets
import statistics
import stat
import sys
import time
from dataclasses import asdict, dataclass, replace as dataclass_replace
from pathlib import Path
from typing import Any, Iterator, Mapping

import yaml

from realhw.acceptance import gate

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_ACCEPTANCE = Path(__file__).with_name("longrun_acceptance.yaml")
LEDGER_PATH = REPO_ROOT / "realhw" / "acceptance" / "candidate_longrun_starts.ndjson"
LEDGER_SUFFIX = ".ndjson"
LEDGER_LOCK_SUFFIX = ".lock"
CHECKPOINT_SUFFIX = ".od09-checkpoint.json"
CHECKPOINT_READ_MAX_ATTEMPTS = 8
CHECKPOINT_TEMP_SUFFIX = ".tmp"
# 最多 7 次替換；6 次退避等待合計 4.7 秒，之後不再重試。
CHECKPOINT_REPLACE_MAX_ATTEMPTS = 7
CHECKPOINT_REPLACE_INITIAL_BACKOFF_S = 0.1
CHECKPOINT_REPLACE_MAX_BACKOFF_S = 1.6
CHECKER_PATH = REPO_ROOT / "tests" / "acceptance" / "check_evidence_index.py"
INITIAL_LEDGER_SHA256 = "f178b18eb6be3deb69e473fa4aa9887451ad6eefbd3d9835eaf7da22011e5fc5"
INITIAL_LEDGER_RECORDS = 2

DEFERRED_KEYS: tuple[str, ...] = ("resources", "min_effective_load", "comparison_uncertainty")
PLATFORMS: tuple[str, ...] = ("linux", "windows")
# 必須等於 Task 15「延後項讀寫契約」表（tests/test_od09_freeze.py::test_per_platform_fields_match_acceptance）
PER_PLATFORM_FIELDS: Mapping[str, tuple[str, ...]] = {
    "resources": ("rss_peak_kb", "rss_steady_kb", "rss_slope_kb_per_h"),
    "min_effective_load": ("min_completed_per_board_source", "max_idle_gap_s"),
    "comparison_uncertainty": ("error_rate_abs_tolerance", "throughput_ratio_tolerance", "stuck_s_tolerance", "max_reruns"),
}
BASELINE_ITEMS: Mapping[str, str] = {"linux": "S0-L3-BASELINE-LINUX-48H", "windows": "S0-L3-BASELINE-WINDOWS-48H"}
FREEZE_ITEM: str = "S0-OD09-DEFERRED-FROZEN"
CANDIDATE_LONGRUN_ITEMS: Mapping[str, str] = {
    "S1B-L3-MIXED-48H-WINDOWS": "windows",
    "S24-L3-LRMIXED-48H-LINUX": "linux",
    "S24-L3-LRMIXED-48H-WINDOWS": "windows",
}
OD09_CODES: tuple[str, ...] = ("HARNESS_OD09_BASELINE_INVALID", "HARNESS_OD09_TOO_LATE", "HARNESS_OD09_NOT_FROZEN")
ADDENDA_TOPIC = "OD-09 延後項凍結"

# 固定公式（§15.11.4）。提案規則原樣寫入 proposal；擁有者只能在 freeze 時以 overrides 明示覆寫。
PROPOSAL_RULES: Mapping[str, str] = {
    "resources.per_platform.<os>.rss_peak_kb": "ceil(1.25 × 該平台基線 rss_peak_kb)",
    "resources.per_platform.<os>.rss_steady_kb": "ceil(1.25 × 該平台基線穩態中位數 rss_steady_median_kb)",
    "resources.per_platform.<os>.rss_slope_kb_per_h": "max(ceil(2 × 該平台基線穩態斜率), 256)",
    "min_effective_load.per_platform.<os>.min_completed_per_board_source": (
        "逐 (com|source)：max(1, floor(0.5 × 該平台基線全程 completed))，鍵為該平台基線出現的全部 (com, source)"
    ),
    "min_effective_load.per_platform.<os>.max_idle_gap_s": "固定 3600",
    "comparison_uncertainty.per_platform.<os>.error_rate_abs_tolerance": "固定 0.002",
    "comparison_uncertainty.per_platform.<os>.throughput_ratio_tolerance": "固定 0.02",
    "comparison_uncertainty.per_platform.<os>.stuck_s_tolerance": "I = max(linux 與 windows 基線的 snapshot_interval_s)",
    "comparison_uncertainty.per_platform.<os>.max_reruns": "固定 1",
}


class Od09Error(Exception):
    """OD-09 守門失敗；`code` 屬於 `OD09_CODES`，`detail` 列出違規項目。"""

    def __init__(self, code: str, detail: list[str] | None = None) -> None:
        if code not in OD09_CODES:
            raise ValueError(f"未知的 OD-09 原因碼：{code}")
        self.code = code
        self.detail = list(detail or [])
        super().__init__(f"{code}: {'; '.join(self.detail)}")


@dataclass(frozen=True)
class BaselineStats:
    platform: str
    artifact_id: str
    daemon_implementation: str
    duration_s: int
    snapshot_interval_s: int
    max_snapshot_gap_s: int
    rss_peak_kb: int
    rss_steady_median_kb: int
    rss_steady_slope_kb_per_h: float
    hourly_done: Mapping[str, Mapping[str, int]]    # "<com>|<source>" -> {"min": n, "p10": n, "hours": h}
    completed_total: Mapping[str, int]              # "<com>|<source>" -> 全程 completed（counting.definitions.completed）


@dataclass(frozen=True)
class _FileSnapshot:
    """記錄非連結路徑、一般檔案 inode 與父目錄身分。"""

    path: Path
    file_id: tuple[int, int] | None
    parent_ids: tuple[tuple[str, tuple[int, int]], ...]


@dataclass(frozen=True)
class CandidatePathSnapshots:
    """一次取得帳本、sidecar 鎖與檢查點的共用身分快照。"""

    ledger: _FileSnapshot
    lock: _FileSnapshot
    checkpoint: _FileSnapshot | None


# --------------------------------------------------------------------------- #
# 共用工具
# --------------------------------------------------------------------------- #
def _canon(value: Any) -> bytes:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")


def _sha256_bytes(raw: bytes) -> str:
    return hashlib.sha256(raw).hexdigest()


def _is_windows_platform() -> bool:
    """回報目前平台，並讓可攜測試注入 Windows sharing violation。"""
    return os.name == "nt"


def _ledger_prefix_for_records(raw: bytes, records: int) -> bytes:
    """取前 N 筆完整 NDJSON 記錄及其後空白行，保留檢查點原始位元組邊界。"""
    offset = 0
    seen = 0
    while offset < len(raw):
        newline = raw.find(b"\n", offset)
        end = len(raw) if newline < 0 else newline + 1
        line_end = end if newline < 0 else newline
        if raw[offset:line_end].strip():
            if seen == records:
                return raw[:offset]
            seen += 1
        offset = end
    return raw


def _sha256_file(path: Path) -> str:
    return _sha256_bytes(Path(path).read_bytes())


def _proposal_digest(proposal: Mapping[str, Any]) -> str:
    body = {key: value for key, value in proposal.items() if key != "proposal_sha256"}
    return _sha256_bytes(_canon(body))


def _parse_iso(value: Any) -> dt.datetime | None:
    if not isinstance(value, str) or not value:
        return None
    try:
        parsed = dt.datetime.fromisoformat(value)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.timezone.utc)
    return parsed


def _require_iso(value: str, *, name: str) -> dt.datetime:
    parsed = _parse_iso(value)
    if parsed is None:
        raise ValueError(f"{name} 必須是 ISO 8601 時間：{value!r}")
    return parsed


def _require_aware_iso(value: str, *, name: str) -> dt.datetime:
    """需要寫入候選 ledger 的時刻必須明確帶時區；回傳解析值但保留呼叫端原字串寫入。"""
    if not isinstance(value, str) or not value:
        raise ValueError(f"{name} 必須是含時區的 ISO 8601 時間：{value!r}")
    normalized = value[:-1] + "+00:00" if value.endswith(("Z", "z")) else value
    try:
        parsed = dt.datetime.fromisoformat(normalized)
    except ValueError as exc:
        raise ValueError(f"{name} 必須是含時區的 ISO 8601 時間：{value!r}") from exc
    if parsed.tzinfo is None or parsed.utcoffset() is None:
        raise ValueError(f"{name} 必須是含時區的 ISO 8601 時間：{value!r}")
    return parsed


def parse_candidate_started_at(value: Any, *, name: str = "started_at") -> dt.datetime:
    """唯讀解析既有 ledger 時刻；沿用 P2 舊語意，把無時區 ISO 8601 解讀為 UTC。"""
    if not isinstance(value, str) or not value:
        raise ValueError(f"{name} 必須是 ISO 8601 時間：{value!r}")
    normalized = value[:-1] + "+00:00" if value.endswith(("Z", "z")) else value
    parsed = _parse_iso(normalized)
    if parsed is None:
        raise ValueError(f"{name} 必須是 ISO 8601 時間：{value!r}")
    return parsed


def _now_iso() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds")


def _read_rows(path: Path) -> list[dict[str, Any]]:
    path = Path(path)
    if not path.is_file():
        raise ValueError(f"缺少證據檔：{path}")
    rows: list[dict[str, Any]] = []
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
        if not line.strip():
            continue
        value = json.loads(line)
        if not isinstance(value, dict):
            raise ValueError(f"{path}:{number} 不是 JSON 物件")
        rows.append(value)
    return rows


def _ledger_lines(ledger_path: Path) -> list[str]:
    """ledger 的非空白行（不解析）。非 UTF-8 的行也計入，使解碼失敗無法繞過時序守門。"""
    path = _resolve_ledger_path(ledger_path, allow_missing=True)
    if not os.path.lexists(path):
        return []
    snapshot = _snapshot_file_path(path, allow_missing=False, label="候選開跑 ledger")
    raw = _read_verified_bytes(snapshot, label="候選開跑 ledger")
    return [line for line in raw.decode("utf-8", errors="replace").split("\n") if line.strip()]


def read_candidate_ledger(ledger_path: Path, *, history_sha256: str | None,
                          history_records: int | None,
                          _snapshots: CandidatePathSnapshots | None = None) -> list[dict[str, Any]]:
    """唯讀解析候選 ledger，並驗證呼叫端提供的完整帳本檢查點。

    `history_sha256` 是目前完整 ledger 原始 bytes 的 SHA-256，`history_records` 是其中完整 NDJSON 紀錄筆數；
    不接受檢查點之後存在未確認的尾段。首次使用 OD-109 歷史時，呼叫端應提供既有兩筆歷史的 SHA 與筆數；
    registration 成功後則保存其回傳的 `ledger_checkpoint`，供下一次 registration 與 T15／T14B consumer 共用。
    檢查點及 checkout 外正式帳本位置由 T6／T14B 透過 manifest 或 run context 保存。本函式不建立或修改檔案。

    缺檔、硬連結、非 UTF-8、缺尾端 LF、檢查點不符、格式錯誤或重複 `run_id` 均以例外拒收。既有列的
    無時區 `started_at` 依 P2 舊語意在記憶體中視為 UTC，不改寫原始 bytes；新登記仍須明確帶時區。舊 S3
    item ID 不在此過濾，因歷史列仍須保留並參與時序計算。
    """
    ledger_path = _resolve_ledger_path(ledger_path, allow_missing=False)
    snapshots = _snapshots or capture_candidate_path_snapshots(ledger_path)
    if _path_identity(ledger_path) != _path_identity(snapshots.ledger.path):
        raise ValueError("候選開跑 ledger 正規化路徑與原始身分快照不符")
    _revalidate_candidate_paths(snapshots)
    raw = _read_verified_bytes(snapshots.ledger, label="候選開跑 ledger")
    _revalidate_candidate_paths(snapshots)
    if raw and not raw.endswith(b"\n"):
        raise ValueError("候選開跑 ledger 缺少尾端 LF，拒絕接受可能遭截短的帳本")
    if (not isinstance(history_sha256, str) or len(history_sha256) != 64
            or any(char not in "0123456789abcdef" for char in history_sha256)
            or not isinstance(history_records, int) or isinstance(history_records, bool) or history_records < 0):
        raise ValueError("完整帳本檢查點必須同時包含小寫 SHA-256 與非負筆數")
    if _sha256_bytes(raw) != history_sha256:
        raise ValueError("候選開跑 ledger 完整帳本 SHA-256 不符，拒絕未錨定的尾段或錯帳本")

    lines = raw.split(b"\n")[:-1] if raw else []
    records = [line for line in lines if line.strip()]
    if len(records) != history_records:
        raise ValueError("候選開跑 ledger 完整帳本筆數不符，拒絕截短或錯帳本")

    rows: list[dict[str, Any]] = []
    seen: set[str] = set()
    for number, raw_line in enumerate(lines, start=1):
        if not raw_line.strip():
            continue
        try:
            row = json.loads(raw_line.decode("utf-8"))
        except (UnicodeDecodeError, ValueError, RecursionError) as exc:
            raise ValueError(f"ledger 第 {number} 行無法解析，拒絕接受：{exc}") from exc
        if not isinstance(row, dict):
            raise ValueError(f"ledger 第 {number} 行不是 JSON 物件")
        run_id = row.get("run_id")
        if not isinstance(run_id, str) or not run_id.strip():
            raise ValueError(f"ledger 第 {number} 行缺少有效 run_id")
        if run_id in seen:
            raise ValueError(f"ledger 第 {number} 行 run_id 重複：{run_id}")
        parse_candidate_started_at(row.get("started_at"), name=f"ledger 第 {number} 行 started_at")
        seen.add(run_id)
        rows.append(row)
    return rows


def _path_identity(path: Path) -> str:
    return os.path.normcase(str(Path(path).resolve(strict=False)))


def _normalize_new_path(path: Path) -> Path:
    """正規化尚不存在的檔案路徑，保留既有父目錄中的符號連結解析。"""
    return Path(path).resolve(strict=False)


def _directory_is_case_insensitive(directory: Path) -> bool:
    """不建立探測檔，透過既有目錄項目判斷大小寫別名是否指向同一檔案。"""
    current = Path(directory).resolve(strict=False)
    try:
        target_device = os.stat(current).st_dev
    except OSError:
        target_device = None

    while True:
        try:
            current_stat = os.stat(current)
            if target_device is not None and current_stat.st_dev != target_device:
                return False
            entries = list(os.scandir(current))
        except OSError:
            entries = []
        for entry in entries:
            alternate_name = entry.name.swapcase()
            if alternate_name == entry.name:
                continue
            alternate = current / alternate_name
            try:
                if os.path.samefile(entry.path, alternate):
                    return True
                return False
            except FileNotFoundError:
                return False
            except OSError:
                continue
        parent = current.parent
        if parent == current:
            return False
        current = parent


def _same_path_identity(left: Path, right: Path) -> bool:
    """以解析路徑、檔案身分及大小寫不敏感目錄的 casefold 比對路徑。"""
    left = Path(left).resolve(strict=False)
    right = Path(right).resolve(strict=False)
    if os.path.normcase(str(left)) == os.path.normcase(str(right)):
        return True
    if os.path.lexists(left) and os.path.lexists(right):
        try:
            if os.path.samefile(left, right):
                return True
        except OSError:
            pass
    left_parent = left.parent.resolve(strict=False)
    right_parent = right.parent.resolve(strict=False)
    if (os.path.normcase(str(left_parent)) == os.path.normcase(str(right_parent))
            and left.name.casefold() == right.name.casefold()
            and _directory_is_case_insensitive(left_parent)):
        return True
    return False


def _file_id_from_stat(value: os.stat_result) -> tuple[int, int]:
    return (int(value.st_dev), int(value.st_ino))


def _is_link_or_reparse(value: os.stat_result) -> bool:
    attributes = getattr(value, "st_file_attributes", 0)
    reparse_flag = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
    return stat.S_ISLNK(value.st_mode) or bool(attributes & reparse_flag)


def _lstat_if_present(path: Path) -> os.stat_result | None:
    try:
        return os.lstat(path)
    except FileNotFoundError:
        return None


def _require_standalone_regular(value: os.stat_result, *, label: str) -> tuple[int, int]:
    if _is_link_or_reparse(value):
        raise ValueError(f"{label} 是符號連結或 reparse point，拒絕接受")
    if not stat.S_ISREG(value.st_mode):
        raise ValueError(f"{label} 必須是一般檔案")
    if value.st_nlink != 1:
        raise ValueError(f"{label} 有硬連結別名，拒絕接受")
    return _file_id_from_stat(value)


def _canonical_non_link_path(path: Path, *, label: str) -> Path:
    """正規化絕對路徑，拒絕路徑任一已存在元件為 symlink 或 reparse point。"""
    supplied = Path(path)
    raw_absolute = supplied if supplied.is_absolute() else Path.cwd() / supplied
    current = Path(raw_absolute.anchor)
    for part in raw_absolute.parts[1:]:
        if part in {"", "."}:
            continue
        if part == "..":
            current = current.parent
            continue
        current = current / part
        value = _lstat_if_present(current)
        if value is not None and _is_link_or_reparse(value):
            subject = "ledger resolve 後的路徑" if label == "候選開跑 ledger" else f"{label} 路徑"
            raise ValueError(f"{subject}含符號連結或 reparse point：{current}")
    lexical = Path(os.path.abspath(os.fspath(raw_absolute)))
    resolved = lexical.resolve(strict=False)
    if not _same_path_identity(lexical, resolved):
        raise ValueError(f"{label} 路徑正規化後身分改變，拒絕接受")
    return resolved


def _snapshot_file_path(path: Path, *, allow_missing: bool, label: str) -> _FileSnapshot:
    canonical = _canonical_non_link_path(path, label=label)
    parent_ids: list[tuple[str, tuple[int, int]]] = []
    for parent in reversed(canonical.parents):
        value = _lstat_if_present(parent)
        if value is None:
            raise ValueError(f"{label} 父目錄不存在：{parent}")
        if _is_link_or_reparse(value):
            raise ValueError(f"{label} 父目錄是符號連結或 reparse point：{parent}")
        if not stat.S_ISDIR(value.st_mode):
            raise ValueError(f"{label} 父路徑不是目錄：{parent}")
        parent_ids.append((str(parent), _file_id_from_stat(value)))

    value = _lstat_if_present(canonical)
    if value is None:
        if not allow_missing:
            raise FileNotFoundError(f"{label} 不存在：{canonical}")
        file_id = None
    else:
        file_id = _require_standalone_regular(value, label=label)
    return _FileSnapshot(canonical, file_id, tuple(parent_ids))


def _revalidate_snapshot(snapshot: _FileSnapshot, *, label: str) -> _FileSnapshot:
    current = _snapshot_file_path(snapshot.path, allow_missing=snapshot.file_id is None, label=label)
    if os.path.normcase(str(current.path)) != os.path.normcase(str(snapshot.path)):
        raise ValueError(f"{label} 正規化路徑在操作期間改變，拒絕接受")
    if current.parent_ids != snapshot.parent_ids:
        raise ValueError(f"{label} 父目錄身分在操作期間改變，拒絕接受")
    if current.file_id != snapshot.file_id:
        raise ValueError(f"{label} 檔案身分在操作期間改變，拒絕接受")
    return current


def _revalidate_candidate_paths(snapshots: CandidatePathSnapshots) -> None:
    _revalidate_snapshot(snapshots.ledger, label="候選開跑 ledger")
    _revalidate_snapshot(snapshots.lock, label="候選開跑鎖檔")
    if snapshots.checkpoint is not None:
        _revalidate_snapshot(snapshots.checkpoint, label="候選開跑 checkpoint-file")


def _replace_lock_snapshot(
    snapshots: CandidatePathSnapshots,
    lock_id: tuple[int, int],
    *,
    checkpoint_anchor: Mapping[str, Any] | None = None,
) -> CandidatePathSnapshots:
    current_lock = _snapshot_file_path(snapshots.lock.path, allow_missing=False, label="候選開跑鎖檔")
    if current_lock.parent_ids != snapshots.lock.parent_ids:
        raise ValueError("候選開跑鎖檔父目錄身分已變更，拒絕接受")
    if snapshots.lock.file_id is not None and snapshots.lock.file_id != lock_id:
        raise ValueError("候選開跑鎖檔在取鎖前後被替換，拒絕接受")
    if current_lock.file_id != lock_id:
        raise ValueError("候選開跑鎖檔取鎖後身分不符，拒絕接受")
    current_ledger = _snapshot_file_path(
        snapshots.ledger.path,
        allow_missing=snapshots.ledger.file_id is None,
        label="候選開跑 ledger",
    )
    if current_ledger.parent_ids != snapshots.ledger.parent_ids:
        raise ValueError("候選開跑 ledger 父目錄身分在等待鎖期間改變，拒絕接受")
    if current_ledger.file_id != snapshots.ledger.file_id:
        raise ValueError("候選開跑 ledger 在等待鎖期間檔案身分改變，拒絕接受")
    current_checkpoint = None
    if snapshots.checkpoint is not None:
        current_checkpoint = _snapshot_file_path(
            snapshots.checkpoint.path,
            allow_missing=snapshots.checkpoint.file_id is None,
            label="候選開跑 checkpoint-file",
        )
        if current_checkpoint.parent_ids != snapshots.checkpoint.parent_ids:
            raise ValueError("候選開跑 checkpoint-file 父目錄身分在等待鎖期間改變，拒絕接受")
        if snapshots.checkpoint.file_id is not None and current_checkpoint.file_id is None:
            raise ValueError("候選開跑 checkpoint-file 在等待鎖期間消失，拒絕接受")
    refreshed = CandidatePathSnapshots(current_ledger, current_lock, current_checkpoint)
    if current_checkpoint is not None:
        _revalidate_candidate_paths(refreshed)
        if checkpoint_anchor is None:
            if snapshots.checkpoint is not None and current_checkpoint.file_id != snapshots.checkpoint.file_id:
                raise ValueError("候選開跑 checkpoint-file 在等待鎖期間改變且沒有可驗證的舊檢查點，拒絕接受")
        else:
            previous_records = checkpoint_anchor.get("records")
            previous_sha256 = checkpoint_anchor.get("sha256")
            if (not isinstance(previous_records, int) or isinstance(previous_records, bool)
                    or previous_records < 0 or not isinstance(previous_sha256, str)):
                raise ValueError("候選開跑等待鎖前檢查點無效，拒絕接受")
            current_checkpoint_doc = read_candidate_checkpoint(
                current_checkpoint.path,
                ledger_path=current_ledger.path,
                _snapshots=refreshed,
                _allow_pre_read_progress=False,
            )
            if current_checkpoint_doc["records"] < previous_records:
                raise ValueError("候選開跑 checkpoint-file 筆數在等待鎖期間回退，拒絕接受")
            ledger_raw = _read_verified_bytes(current_ledger, label="候選開跑 ledger")
            prefix = _ledger_prefix_for_records(ledger_raw, previous_records)
            if _sha256_bytes(prefix) != previous_sha256:
                raise ValueError("候選開跑 ledger 前綴與等待鎖前檢查點不符，拒絕接受")
    return refreshed


def _open_verified_file(
    snapshot: _FileSnapshot,
    *,
    flags: int,
    label: str,
) -> tuple[int, tuple[int, int]]:
    """以 no-follow flags 開啟，並比較路徑、fd 與操作前記錄的 inode。"""
    _revalidate_snapshot(snapshot, label=label)
    path_value = os.lstat(snapshot.path)
    path_id = _require_standalone_regular(path_value, label=label)
    open_flags = flags | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
    if os.name == "nt":
        open_flags |= getattr(os, "O_BINARY", 0)
    descriptor = os.open(snapshot.path, open_flags)
    try:
        opened = os.fstat(descriptor)
        opened_id = _require_standalone_regular(opened, label=label)
        if opened_id != path_id or (snapshot.file_id is not None and opened_id != snapshot.file_id):
            raise ValueError(f"{label} 開啟後檔案身分不符，拒絕接受")
        _revalidate_snapshot(dataclass_replace(snapshot, file_id=opened_id), label=label)
        return descriptor, opened_id
    except BaseException:
        os.close(descriptor)
        raise


def _read_verified_bytes(
    snapshot: _FileSnapshot,
    *,
    label: str,
) -> bytes:
    descriptor, opened_id = _open_verified_file(snapshot, flags=os.O_RDONLY, label=label)
    try:
        with os.fdopen(descriptor, "rb") as stream:
            raw = stream.read()
    except BaseException:
        # fdopen 擁有 descriptor；其建構失敗時才需要自行關閉。
        raise
    _revalidate_snapshot(dataclass_replace(snapshot, file_id=opened_id), label=label)
    return raw


def _write_verified_append(snapshot: _FileSnapshot, raw: bytes, *, label: str) -> None:
    descriptor, opened_id = _open_verified_file(
        snapshot,
        flags=os.O_WRONLY | os.O_APPEND,
        label=label,
    )
    try:
        with os.fdopen(descriptor, "ab") as stream:
            stream.write(raw)
            stream.flush()
            os.fsync(stream.fileno())
    except BaseException:
        raise
    _revalidate_snapshot(dataclass_replace(snapshot, file_id=opened_id), label=label)


def _looks_like_atomic_temp_path(path: Path) -> bool:
    """保留原子更新產生的隱藏 `.name.<random>.tmp` 命名空間，不把它當檢查點。"""
    name = Path(path).name
    return (name.startswith(".") and name.casefold().endswith(CHECKPOINT_TEMP_SUFFIX.casefold())
            and len(name.split(".")) >= 4)


def _has_suffix(path: Path, suffix: str) -> bool:
    """以 casefold 比對單一路徑元件的命名空間後綴。"""
    return Path(path).name.casefold().endswith(suffix.casefold())


def _resolve_ledger_path(ledger_path: Path, *, allow_missing: bool) -> Path:
    """驗證帳本命名空間，拒絕任何 symlink／reparse 元件並回傳實際路徑。"""
    ledger_input = Path(ledger_path)
    if not _has_suffix(ledger_input, LEDGER_SUFFIX):
        raise ValueError(f"ledger 路徑必須以 `{LEDGER_SUFFIX}` 結尾")
    ledger = _canonical_non_link_path(ledger_input, label="候選開跑 ledger")
    if not _has_suffix(ledger, LEDGER_SUFFIX):
        raise ValueError(f"ledger resolve 後的路徑必須以 `{LEDGER_SUFFIX}` 結尾")
    value = _lstat_if_present(ledger)
    if value is None:
        if not allow_missing:
            raise FileNotFoundError(f"候選開跑 ledger 不存在：{ledger}")
    else:
        _require_standalone_regular(value, label="候選開跑 ledger")
    return ledger


def _validate_checkpoint_suffix(checkpoint_path: Path, *, resolved: bool = False) -> None:
    """拒絕不在專用檢查點命名空間內的呼叫端或實際路徑。"""
    if not _has_suffix(checkpoint_path, CHECKPOINT_SUFFIX):
        prefix = "resolve 後的 " if resolved else ""
        raise ValueError(
            f"checkpoint-file {prefix}路徑檔名後綴必須是 `{CHECKPOINT_SUFFIX}`"
        )


def _validate_checkpoint_path_identity(
    ledger_path: Path,
    checkpoint_file: Path,
    *,
    allow_missing_ledger: bool = False,
) -> tuple[Path, Path]:
    """在任何帳本 I/O 或取得 sidecar 鎖之前驗證路徑與檔案別名。"""
    ledger_input = Path(ledger_path)
    checkpoint_input = Path(checkpoint_file)
    _validate_checkpoint_suffix(checkpoint_input)
    ledger = _resolve_ledger_path(ledger_input, allow_missing=allow_missing_ledger)
    checkpoint = _canonical_non_link_path(checkpoint_input, label="候選開跑 checkpoint-file")
    _validate_checkpoint_suffix(checkpoint, resolved=True)
    lock_path = ledger.with_name(ledger.name + LEDGER_LOCK_SUFFIX)
    lock_stat = _lstat_if_present(lock_path)
    if lock_stat is not None:
        _require_standalone_regular(lock_stat, label="候選開跑鎖檔")
    checkpoint_stat = _lstat_if_present(checkpoint)
    if checkpoint_stat is not None:
        _require_standalone_regular(checkpoint_stat, label="既有 checkpoint-file")
    protected_paths = (
        ledger,
        lock_path,
        ledger.with_name("." + ledger.name + ".tmp"),
        ledger.with_name(ledger.name + ".tmp"),
    )
    if any(_same_path_identity(checkpoint, protected) for protected in protected_paths):
        raise ValueError("checkpoint-file 必須與 ledger、sidecar 鎖及帳本輔助檔路徑分離")
    if _looks_like_atomic_temp_path(checkpoint):
        raise ValueError("checkpoint-file 不得使用原子更新暫存檔的命名樣式")

    return ledger, checkpoint


def capture_candidate_path_snapshots(
    ledger_path: Path,
    *,
    checkpoint_file: Path | None = None,
    allow_missing_ledger: bool = False,
    allow_missing_checkpoint: bool = False,
) -> CandidatePathSnapshots:
    """由 init、registration 與 consumer 共用，取得完整路徑及 inode 快照。"""
    if checkpoint_file is not None:
        ledger, checkpoint = _validate_checkpoint_path_identity(
            ledger_path,
            checkpoint_file,
            allow_missing_ledger=allow_missing_ledger,
        )
        checkpoint_snapshot = _snapshot_file_path(
            checkpoint,
            allow_missing=allow_missing_checkpoint,
            label="候選開跑 checkpoint-file",
        )
    else:
        ledger = _resolve_ledger_path(ledger_path, allow_missing=allow_missing_ledger)
        checkpoint_snapshot = None
    lock = ledger.with_name(ledger.name + LEDGER_LOCK_SUFFIX)
    ledger_snapshot = _snapshot_file_path(
        ledger,
        allow_missing=allow_missing_ledger,
        label="候選開跑 ledger",
    )
    lock_snapshot = _snapshot_file_path(lock, allow_missing=True, label="候選開跑鎖檔")
    if checkpoint_snapshot is not None:
        for left, right in (
            (ledger_snapshot.path, lock_snapshot.path),
            (ledger_snapshot.path, checkpoint_snapshot.path),
            (lock_snapshot.path, checkpoint_snapshot.path),
        ):
            if _same_path_identity(left, right):
                raise ValueError("ledger、sidecar 鎖與 checkpoint-file 必須是不同路徑與檔案")
    return CandidatePathSnapshots(ledger_snapshot, lock_snapshot, checkpoint_snapshot)


def _checkpoint_document(ledger_path: Path, sha256: str, records: int) -> dict[str, Any]:
    return {
        "format_version": 1,
        "ledger_path": str(Path(ledger_path).resolve()),
        "sha256": sha256,
        "records": records,
    }


def _checkpoint_bytes(ledger_path: Path, sha256: str, records: int) -> bytes:
    return (_canon(_checkpoint_document(ledger_path, sha256, records)) + b"\n")


def _refresh_checkpoint_read_snapshots(
    snapshots: CandidatePathSnapshots,
    *,
    allow_pre_read_progress: bool,
) -> tuple[CandidatePathSnapshots, bool]:
    """重取檢查點讀取期間的身分；只容許檢查點原子前進與鎖檔首次建立。"""
    if snapshots.checkpoint is None:
        raise ValueError("候選開跑 checkpoint-file 身分快照缺漏")

    ledger = _snapshot_file_path(
        snapshots.ledger.path, allow_missing=False, label="候選開跑 ledger"
    )
    if (ledger.path != snapshots.ledger.path
            or ledger.parent_ids != snapshots.ledger.parent_ids
            or ledger.file_id != snapshots.ledger.file_id):
        raise ValueError("候選開跑 ledger 身分在檢查點讀取期間改變，拒絕接受")

    lock = _snapshot_file_path(
        snapshots.lock.path, allow_missing=True, label="候選開跑鎖檔"
    )
    if lock.path != snapshots.lock.path or lock.parent_ids != snapshots.lock.parent_ids:
        raise ValueError("候選開跑鎖檔路徑或父目錄身分在檢查點讀取期間改變，拒絕接受")
    lock_created = snapshots.lock.file_id is None and lock.file_id is not None
    if lock_created and not allow_pre_read_progress:
        raise ValueError("候選開跑鎖檔在取鎖後讀取檢查點時才建立，拒絕接受")
    if snapshots.lock.file_id is not None and lock.file_id != snapshots.lock.file_id:
        raise ValueError("候選開跑鎖檔身分在檢查點讀取期間改變，拒絕接受")

    checkpoint = _snapshot_file_path(
        snapshots.checkpoint.path,
        allow_missing=False,
        label="候選開跑 checkpoint-file",
    )
    if (checkpoint.path != snapshots.checkpoint.path
            or checkpoint.parent_ids != snapshots.checkpoint.parent_ids):
        raise ValueError("候選開跑 checkpoint-file 路徑或父目錄身分在讀取期間改變，拒絕接受")
    checkpoint_changed = checkpoint.file_id != snapshots.checkpoint.file_id
    if checkpoint_changed and not allow_pre_read_progress:
        raise ValueError("候選開跑 checkpoint-file 檔案身分在取鎖後讀取期間改變，拒絕接受")
    return (
        CandidatePathSnapshots(ledger, lock, checkpoint),
        lock_created or checkpoint_changed,
    )


def read_candidate_checkpoint_with_snapshots(
    checkpoint_file: Path,
    *,
    ledger_path: Path,
    _snapshots: CandidatePathSnapshots | None = None,
    _allow_pre_read_progress: bool = True,
) -> tuple[dict[str, Any], CandidatePathSnapshots]:
    """有界重讀檢查點，並回傳與讀值相符的最新路徑快照。

    檢查點 JSON 格式為 `{"format_version":1,"ledger_path":"<絕對路徑>","sha256":"<小寫 SHA-256>","records":N}`。
    帳本名稱須以 `.ndjson` 結尾，檢查點輸入及 resolve 後名稱都須以 `.od09-checkpoint.json` 結尾；後綴以 casefold 比對。
    帳本、鎖檔與檢查點皆須位於非連結路徑，且為 `st_nlink == 1` 的獨立一般檔案；偵測到 symlink、reparse point、
    硬連結或路徑／父目錄替換時拒收。讀取期間若檢查點以同目錄原子替換，或 sidecar 鎖由不存在首次建立，
    會重取身分並重新讀取，最多 `CHECKPOINT_READ_MAX_ATTEMPTS` 次；帳本 inode 改變、鎖檔既有身分改變、
    連結、後綴或目錄不符都立即拒收。完整阻止最後一次路徑核對與系統呼叫間的惡意父目錄替換需 dirfd／openat，
    Windows 無完全等價介面，故採逐階 lstat 與操作前後快照作 fail-closed 防線。
    此函式只驗證檢查點結構與帳本身分；呼叫 `read_candidate_ledger` 的 consumer 仍須驗證整本帳本。
    """
    ledger_path, checkpoint_path = _validate_checkpoint_path_identity(
        ledger_path, checkpoint_file, allow_missing_ledger=False
    )
    snapshots = _snapshots or capture_candidate_path_snapshots(
        ledger_path,
        checkpoint_file=checkpoint_path,
        allow_missing_ledger=False,
        allow_missing_checkpoint=False,
    )
    if snapshots.checkpoint is None:
        raise ValueError("候選開跑 checkpoint-file 身分快照缺漏")
    if (_path_identity(ledger_path) != _path_identity(snapshots.ledger.path)
            or _path_identity(checkpoint_path) != _path_identity(snapshots.checkpoint.path)):
        raise ValueError("候選開跑 checkpoint-file 路徑與原始身分快照不符")

    for _attempt in range(CHECKPOINT_READ_MAX_ATTEMPTS):
        snapshots, changed_before_read = _refresh_checkpoint_read_snapshots(
            snapshots, allow_pre_read_progress=_allow_pre_read_progress
        )
        if changed_before_read:
            continue
        assert snapshots.checkpoint is not None
        try:
            raw = _read_verified_bytes(snapshots.checkpoint, label="候選開跑 checkpoint-file")
        except (OSError, ValueError) as exc:
            refreshed, changed_during_read = _refresh_checkpoint_read_snapshots(
                snapshots, allow_pre_read_progress=_allow_pre_read_progress
            )
            if changed_during_read:
                snapshots = refreshed
                continue
            raise ValueError(f"候選開跑檢查點無法解析：{checkpoint_path.name}：{exc}") from exc
        refreshed, changed_during_read = _refresh_checkpoint_read_snapshots(
            snapshots, allow_pre_read_progress=_allow_pre_read_progress
        )
        if changed_during_read:
            snapshots = refreshed
            continue
        try:
            doc = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, ValueError, RecursionError) as exc:
            raise ValueError(f"候選開跑檢查點無法解析：{checkpoint_path.name}：{exc}") from exc
        refreshed, changed_during_parse = _refresh_checkpoint_read_snapshots(
            refreshed, allow_pre_read_progress=_allow_pre_read_progress
        )
        if changed_during_parse:
            snapshots = refreshed
            continue
        snapshots = refreshed
        break
    else:
        raise ValueError(
            f"候選開跑 checkpoint-file 或 sidecar 鎖在讀取期間持續變動，超過重取上限 "
            f"{CHECKPOINT_READ_MAX_ATTEMPTS} 次，拒絕接受"
        )

    if not isinstance(doc, dict):
        raise ValueError("候選開跑檢查點必須是 JSON 物件")
    sha256 = doc.get("sha256")
    records = doc.get("records")
    checkpoint_ledger = doc.get("ledger_path")
    if isinstance(doc.get("format_version"), bool) or doc.get("format_version") != 1:
        raise ValueError("候選開跑檢查點 format_version 必須為 1")
    if (not isinstance(sha256, str) or len(sha256) != 64
            or any(char not in "0123456789abcdef" for char in sha256)):
        raise ValueError("候選開跑檢查點 sha256 必須是小寫 SHA-256")
    if not isinstance(records, int) or isinstance(records, bool) or records < 0:
        raise ValueError("候選開跑檢查點 records 必須是非負整數")
    if (not isinstance(checkpoint_ledger, str) or not Path(checkpoint_ledger).is_absolute()
            or _path_identity(Path(checkpoint_ledger)) != _path_identity(ledger_path)):
        raise ValueError("候選開跑檢查點 ledger_path 與指定帳本不符")
    return {"sha256": sha256, "records": records}, snapshots


def read_candidate_checkpoint(
    checkpoint_file: Path,
    *,
    ledger_path: Path,
    _snapshots: CandidatePathSnapshots | None = None,
    _return_snapshots: bool = False,
    _allow_pre_read_progress: bool = True,
) -> dict[str, Any] | tuple[dict[str, Any], CandidatePathSnapshots]:
    """唯讀載入檢查點；內部呼叫端可一併取得與讀值相符的最新快照。"""
    checkpoint, snapshots = read_candidate_checkpoint_with_snapshots(
        checkpoint_file,
        ledger_path=ledger_path,
        _snapshots=_snapshots,
        _allow_pre_read_progress=_allow_pre_read_progress,
    )
    if _return_snapshots:
        return checkpoint, snapshots
    return checkpoint


def _write_exclusive_bytes(path: Path, raw: bytes, *, label: str) -> _FileSnapshot:
    """以 O_EXCL／O_NOFOLLOW 建立獨立一般檔案，並回傳建立後的身分快照。"""
    snapshot = _snapshot_file_path(path, allow_missing=True, label=label)
    if snapshot.file_id is not None:
        raise FileExistsError(f"{label} 已存在：{snapshot.path}")
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    flags |= getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0)
    if os.name == "nt":
        flags |= getattr(os, "O_BINARY", 0)
    descriptor = os.open(snapshot.path, flags, 0o600)
    try:
        opened = os.fstat(descriptor)
        opened_id = _require_standalone_regular(opened, label=label)
        with os.fdopen(descriptor, "wb") as stream:
            stream.write(raw)
            stream.flush()
            os.fsync(stream.fileno())
    except BaseException:
        try:
            os.close(descriptor)
        except OSError:
            pass
        raise
    created = _snapshot_file_path(snapshot.path, allow_missing=False, label=label)
    if created.parent_ids != snapshot.parent_ids or created.file_id != opened_id:
        raise ValueError(f"{label} 建立期間路徑身分改變，拒絕接受")
    return created


def _fsync_directory(path: Path) -> None:
    if os.name == "nt":
        return
    directory = _canonical_non_link_path(Path(path), label="候選開跑檔案父目錄")
    before = os.lstat(directory)
    if _is_link_or_reparse(before) or not stat.S_ISDIR(before.st_mode):
        raise ValueError("候選開跑檔案父目錄不是一般目錄")
    flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0)
    flags |= getattr(os, "O_CLOEXEC", 0)
    descriptor = os.open(directory, flags)
    try:
        opened = os.fstat(descriptor)
        if _file_id_from_stat(opened) != _file_id_from_stat(before) or not stat.S_ISDIR(opened.st_mode):
            raise ValueError("候選開跑檔案父目錄開啟後身分改變")
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def init_candidate_ledger(ledger_path: Path, checkpoint_file: Path) -> dict[str, Any]:
    """一次性以 bytes 複製 OD-109 歷史並排他建立完整檢查點，任一目的檔存在即拒收。

    初始來源必須仍符合 `INITIAL_LEDGER_SHA256` 與 `INITIAL_LEDGER_RECORDS`。帳本與 JSON 檢查點皆以
    `O_EXCL` 建立並 fsync；檢查點含 format_version、ledger_path、sha256、records。ledger 檔名須以 `.ndjson`
    結尾，檢查點檔名須以 `.od09-checkpoint.json` 結尾；呼叫端路徑與 resolve 後路徑都須符合，後綴以 casefold 比對。
    正式路徑由 T6／T14B 決定。ledger、sidecar 鎖、檢查點必須位於非連結路徑，且為 `st_nlink == 1` 的獨立一般檔案；
    偵測到 symlink、reparse point、硬連結或操作期間的檔案／父目錄替換時一律拒收。完整避免最後一次路徑核對與系統呼叫間
    的父目錄 TOCTOU 需 dirfd／openat，Windows 沒有完全等價介面；目前以逐階 lstat 與身分快照拒收可觀測變更。若程序在兩檔
    建立之間中斷，保留已建立檔案並停止重試；不得覆寫或回到初始檢查點。
    """
    ledger_input = Path(ledger_path)
    checkpoint_input = Path(checkpoint_file)
    ledger_path, checkpoint_file = _validate_checkpoint_path_identity(
        ledger_input, checkpoint_input, allow_missing_ledger=True
    )
    if os.path.lexists(ledger_input) or os.path.lexists(checkpoint_input):
        raise ValueError("ledger 或 checkpoint-file 已存在；拒絕初始化與覆寫")

    ledger_path.parent.mkdir(parents=True, exist_ok=True)
    checkpoint_file.parent.mkdir(parents=True, exist_ok=True)
    ledger_path, checkpoint_file = _validate_checkpoint_path_identity(
        ledger_path, checkpoint_file, allow_missing_ledger=True
    )
    if os.path.lexists(ledger_path) or os.path.lexists(checkpoint_file):
        raise ValueError("ledger 或 checkpoint-file 已存在；拒絕初始化與覆寫")

    source_snapshot = _snapshot_file_path(LEDGER_PATH, allow_missing=False, label="repo 內 OD-109 ledger")
    raw = _read_verified_bytes(source_snapshot, label="repo 內 OD-109 ledger")
    rows = read_candidate_ledger(
        LEDGER_PATH,
        history_sha256=INITIAL_LEDGER_SHA256,
        history_records=INITIAL_LEDGER_RECORDS,
    )
    if len(rows) != INITIAL_LEDGER_RECORDS or _sha256_bytes(raw) != INITIAL_LEDGER_SHA256:
        raise ValueError("repo 內 OD-109 初始歷史 SHA 或筆數不符；拒絕初始化")

    snapshots = capture_candidate_path_snapshots(
        ledger_path,
        checkpoint_file=checkpoint_file,
        allow_missing_ledger=True,
        allow_missing_checkpoint=True,
    )
    with _ledger_lock(ledger_path) as lock_id:
        snapshots = _replace_lock_snapshot(snapshots, lock_id)
        _revalidate_candidate_paths(snapshots)
        ledger_path, checkpoint_file = _validate_checkpoint_path_identity(
            ledger_path, checkpoint_file, allow_missing_ledger=True
        )
        if os.path.lexists(ledger_path) or os.path.lexists(checkpoint_file):
            raise ValueError("ledger 或 checkpoint-file 已存在；拒絕初始化與覆寫")
        created_ledger = _write_exclusive_bytes(ledger_path, raw, label="候選開跑 ledger")
        if created_ledger.parent_ids != snapshots.ledger.parent_ids:
            raise ValueError("候選開跑 ledger 父目錄身分已變更，拒絕初始化")
        snapshots = dataclass_replace(snapshots, ledger=created_ledger)
        _fsync_directory(ledger_path.parent)
        _revalidate_candidate_paths(snapshots)
        created_checkpoint = _write_exclusive_bytes(
            checkpoint_file,
            _checkpoint_bytes(ledger_path, INITIAL_LEDGER_SHA256, INITIAL_LEDGER_RECORDS),
            label="候選開跑 checkpoint-file",
        )
        if (snapshots.checkpoint is None
                or created_checkpoint.parent_ids != snapshots.checkpoint.parent_ids):
            raise ValueError("候選開跑 checkpoint-file 父目錄身分已變更，拒絕初始化")
        snapshots = dataclass_replace(snapshots, checkpoint=created_checkpoint)
        _fsync_directory(checkpoint_file.parent)
        _revalidate_candidate_paths(snapshots)
    return {
        "ledger_checkpoint": {"sha256": INITIAL_LEDGER_SHA256, "records": INITIAL_LEDGER_RECORDS}
    }


def _write_checkpoint_temp(checkpoint_file: Path, raw: bytes) -> tuple[Path, _FileSnapshot]:
    """在 checkpoint 實際目錄以 O_EXCL 建立唯一 `.tmp` 檔並同步內容。"""
    checkpoint_file = _canonical_non_link_path(checkpoint_file, label="候選開跑 checkpoint-file")
    parent_snapshot = _snapshot_file_path(
        checkpoint_file,
        allow_missing=False,
        label="候選開跑 checkpoint-file",
    )
    for _attempt in range(32):
        temp_path = checkpoint_file.with_name(
            f".{checkpoint_file.name}.{secrets.token_hex(12)}{CHECKPOINT_TEMP_SUFFIX}"
        )
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
        flags |= getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0)
        if os.name == "nt":
            flags |= getattr(os, "O_BINARY", 0)
        try:
            descriptor = os.open(temp_path, flags, 0o600)
        except FileExistsError:
            continue
        try:
            opened = os.fstat(descriptor)
            opened_id = _require_standalone_regular(opened, label="候選開跑 checkpoint 暫存檔")
            with os.fdopen(descriptor, "wb") as stream:
                stream.write(raw)
                stream.flush()
                os.fsync(stream.fileno())
        except BaseException:
            try:
                os.close(descriptor)
            except OSError:
                pass
            raise
        snapshot = _snapshot_file_path(temp_path, allow_missing=False, label="候選開跑 checkpoint 暫存檔")
        if snapshot.file_id != opened_id or snapshot.parent_ids != parent_snapshot.parent_ids:
            raise ValueError("候選開跑 checkpoint 暫存檔建立期間身分改變，拒絕替換")
        if not _looks_like_atomic_temp_path(temp_path):
            raise ValueError("候選開跑 checkpoint 暫存檔名稱不符專用格式")
        return temp_path, snapshot
    raise FileExistsError("無法建立唯一的候選開跑 checkpoint 暫存檔")


def _unlink_if_owned(snapshot: _FileSnapshot) -> None:
    try:
        current = _snapshot_file_path(snapshot.path, allow_missing=False, label="候選開跑 checkpoint 暫存檔")
    except FileNotFoundError:
        return
    if current.file_id == snapshot.file_id:
        snapshot.path.unlink()


def _replace_checkpoint(
    checkpoint_file: Path,
    ledger_path: Path,
    sha256: str,
    records: int,
    run_id: str,
    *,
    snapshots: CandidatePathSnapshots,
) -> _FileSnapshot:
    ledger_path, checkpoint_file = _validate_checkpoint_path_identity(
        ledger_path, checkpoint_file, allow_missing_ledger=False
    )
    if snapshots.checkpoint is None:
        raise ValueError("候選開跑 checkpoint-file 身分快照缺漏")
    if (_path_identity(ledger_path) != _path_identity(snapshots.ledger.path)
            or _path_identity(checkpoint_file) != _path_identity(snapshots.checkpoint.path)):
        raise ValueError("候選開跑檢查點替換路徑與身分快照不符")
    _revalidate_candidate_paths(snapshots)
    temp_path: Path | None = None
    temp_snapshot: _FileSnapshot | None = None
    try:
        temp_path, temp_snapshot = _write_checkpoint_temp(
            checkpoint_file,
            _checkpoint_bytes(ledger_path, sha256, records),
        )
        backoff_s = CHECKPOINT_REPLACE_INITIAL_BACKOFF_S
        for attempt in range(CHECKPOINT_REPLACE_MAX_ATTEMPTS):
            # 每次替換（含重試）前，都依 R6 規則重新核對 checkpoint 與本次建立的 tmp 身分。
            _revalidate_candidate_paths(snapshots)
            _revalidate_snapshot(temp_snapshot, label="候選開跑 checkpoint 暫存檔")
            try:
                os.replace(temp_path, checkpoint_file)
                break
            except PermissionError as exc:
                retryable = _is_windows_platform() and getattr(exc, "winerror", None) in (5, 32)
                if not retryable:
                    raise
                if attempt + 1 >= CHECKPOINT_REPLACE_MAX_ATTEMPTS:
                    raise ValueError(
                        "帳本已追加並 fsync，但檢查點未更新；"
                        f"新檢查點 sha256={sha256} records={records}；"
                        f"run_id={run_id}；須依 runbook 的崩潰窗口程序處理"
                    ) from exc
                time.sleep(backoff_s)
                backoff_s = min(backoff_s * 2, CHECKPOINT_REPLACE_MAX_BACKOFF_S)
        updated = _snapshot_file_path(
            checkpoint_file,
            allow_missing=False,
            label="候選開跑 checkpoint-file",
        )
        if (updated.file_id != temp_snapshot.file_id
                or updated.parent_ids != snapshots.checkpoint.parent_ids):
            raise ValueError("候選開跑 checkpoint-file 替換後身分不符，拒絕接受")
        _fsync_directory(checkpoint_file.parent)
        return updated
    except BaseException:
        if temp_snapshot is not None:
            _unlink_if_owned(temp_snapshot)
        raise


@contextlib.contextmanager
def _ledger_lock(ledger_path: Path) -> Iterator[tuple[int, int]]:
    """以獨立 sidecar 一般檔跨程序互斥，並拒絕鎖檔連結或等待期間 inode 替換。"""
    ledger_path = _resolve_ledger_path(ledger_path, allow_missing=True)
    lock_path = ledger_path.with_name(ledger_path.name + LEDGER_LOCK_SUFFIX)
    lock_snapshot = _snapshot_file_path(lock_path, allow_missing=True, label="候選開跑鎖檔")
    flags = os.O_RDWR | os.O_CREAT
    flags |= getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0)
    if os.name == "nt":
        flags |= getattr(os, "O_BINARY", 0)
    descriptor = os.open(lock_path, flags, 0o600)
    acquired = False
    try:
        opened_id = _require_standalone_regular(os.fstat(descriptor), label="候選開跑鎖檔")
        if lock_snapshot.file_id is not None and opened_id != lock_snapshot.file_id:
            raise ValueError("候選開跑鎖檔在開啟前後被替換，拒絕接受")
        opened_path = _snapshot_file_path(lock_path, allow_missing=False, label="候選開跑鎖檔")
        if opened_path.file_id != opened_id or opened_path.parent_ids != lock_snapshot.parent_ids:
            raise ValueError("候選開跑鎖檔開啟後路徑身分不符，拒絕接受")

        if os.name == "nt":
            import msvcrt

            os.lseek(descriptor, 0, os.SEEK_SET)
            msvcrt.locking(descriptor, msvcrt.LK_LOCK, 1)
            unlock = lambda: (os.lseek(descriptor, 0, os.SEEK_SET), msvcrt.locking(descriptor, msvcrt.LK_UNLCK, 1))
        else:
            import fcntl

            fcntl.flock(descriptor, fcntl.LOCK_EX)
            unlock = lambda: fcntl.flock(descriptor, fcntl.LOCK_UN)
        acquired = True

        after_lock = _snapshot_file_path(lock_path, allow_missing=False, label="候選開跑鎖檔")
        after_lock_fd_id = _require_standalone_regular(os.fstat(descriptor), label="候選開跑鎖檔")
        if after_lock.file_id != after_lock_fd_id or after_lock_fd_id != opened_id:
            raise ValueError("候選開跑鎖檔在等待鎖期間被替換，拒絕接受")
        if after_lock.parent_ids != lock_snapshot.parent_ids:
            raise ValueError("候選開跑鎖檔父目錄在等待鎖期間改變，拒絕接受")
        try:
            yield opened_id
            final_path = _snapshot_file_path(lock_path, allow_missing=False, label="候選開跑鎖檔")
            if final_path.file_id != opened_id or final_path.parent_ids != lock_snapshot.parent_ids:
                raise ValueError("候選開跑鎖檔在持鎖期間被替換，拒絕接受")
        finally:
            if acquired:
                unlock()
                acquired = False
    finally:
        if acquired:
            try:
                unlock()
            except OSError:
                pass
        os.close(descriptor)


def _write_compact_json(path: Path, value: Any) -> None:
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="\n") as stream:
        stream.write(json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n")


def _ceil_scaled(value: int, numerator: int, denominator: int) -> int:
    """整數運算的 ceil(numerator × value / denominator)，避免浮點誤差。"""
    return -(-numerator * int(value) // denominator)


def _nearest_rank_p10(values: list[int]) -> int:
    if not values:
        return 0
    ordered = sorted(values)
    rank = max(1, math.ceil(0.10 * len(ordered)))
    return ordered[rank - 1]


def _verify_index_item(index_path: Path, item_id: str, *, root: Path) -> tuple[dict[str, Any] | None, list[str]]:
    """依路徑載入 tests/acceptance/check_evidence_index.py 的 verify_item（不依賴後續階段的索引）。"""
    spec = importlib.util.spec_from_file_location("od09_check_evidence_index", CHECKER_PATH)
    if spec is None or spec.loader is None:
        raise ImportError(f"無法載入證據索引檢查器：{CHECKER_PATH}")
    module = sys.modules.get(spec.name)
    if module is None:
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
    return module.verify_item(Path(index_path), item_id, root=Path(root))


# --------------------------------------------------------------------------- #
# 工作負載與基線統計
# --------------------------------------------------------------------------- #
def workload(acceptance_path: Path) -> Mapping[str, Any]:
    """回傳門檻檔的 workload 段（時長、快照間隔、缺口係數的唯一來源）。"""
    content, _meta = gate.load_acceptance(Path(acceptance_path))
    return content["workload"]


def _counting(acceptance_path: Path = DEFAULT_ACCEPTANCE) -> Mapping[str, Any]:
    content, _meta = gate.load_acceptance(Path(acceptance_path))
    return content["counting"]


def _snapshot_path(case_dir: Path) -> Path:
    """snapshots.ndjson 優先取 case 目錄；缺則取同層 report/（gate 的 report_dir 佈局）。"""
    for candidate in (case_dir / "snapshots.ndjson", case_dir.parent / "report" / "snapshots.ndjson"):
        if candidate.is_file():
            return candidate
    raise ValueError(f"缺少 snapshots.ndjson：{case_dir}")


def _event_span(events: list[dict[str, Any]]) -> tuple[float, float]:
    """連續時長的唯一定義與 gate `continuous_duration` 相同：恰一個 start、一個 stop、無 sigint。"""
    starts = [row for row in events if row.get("kind") == "start"]
    stops = [row for row in events if row.get("kind") == "stop"]
    sigint = any(row.get("kind") == "sigint" for row in events)
    if len(starts) != 1 or len(stops) != 1 or sigint:
        raise ValueError(
            f"基線 events 必須恰有一個 start、一個 stop 且無 sigint"
            f"（start={len(starts)} stop={len(stops)} sigint={sigint}）"
        )
    return float(starts[0]["t"]), float(stops[0]["t"])


def baseline_stats(case_dir: Path, *, platform: str, release_manifest: Path) -> BaselineStats:
    """由單一平台 24 h 基線 case 目錄（OD-94）計算統計（不做門檻判定；違規檢查見 validate_baseline）。

    時間基準與 gate 相同：時長取 `stop.t - start.t`，快照以相對 start 計，視窗為 `[0, duration]`；
    頭尾缺口（首快照前、末快照後）與相鄰間隔一併計入 `max_snapshot_gap_s`，與 gate 的觀測缺口判定一致。
    """
    if platform not in PLATFORMS:
        raise ValueError(f"未知 platform：{platform}")
    case_dir = Path(case_dir)
    events = _read_rows(case_dir / "events.ndjson")
    start_t, stop_t = _event_span(events)
    duration_s = int(stop_t - start_t)
    if duration_s <= 0:
        raise ValueError("基線時長必須為正")

    window: list[dict[str, Any]] = []
    for row in sorted(_read_rows(_snapshot_path(case_dir)), key=lambda item: float(item["t"])):
        relative = float(row["t"]) - start_t
        if 0.0 <= relative <= duration_s:
            window.append({**row, "t": relative})
    if len(window) < 2:
        raise ValueError("snapshots 不足，無法計算基線")
    times = [float(row["t"]) for row in window]
    gaps = [later - earlier for earlier, later in zip(times, times[1:])]
    interval_s = int(statistics.median(gaps))
    if interval_s < 1:
        raise ValueError("snapshot 間隔無效")
    max_gap_s = int(max([*gaps, times[0], duration_s - times[-1]]))

    resources = gate._stats_resources(window, float(duration_s), interval_s)
    if resources["peak_kb"] is None or resources["steady_kb"] is None or resources["slope_kb_per_h"] is None:
        raise ValueError("snapshots 缺 rss_kb，或穩態窗（最後 24 h）資料不足")

    counts = gate.count_commands(events, _counting())
    done_by_hour: dict[str, dict[int, int]] = {}
    for row in events:
        if row.get("kind") != "done":
            continue
        com, source = row.get("com"), row.get("source")
        if com is None or source is None:
            continue
        key = f"{com}|{source}"
        relative = float(row.get("t", 0) or 0) - start_t
        if relative < 0 or relative > duration_s:
            continue
        hour = int(relative // 3600)
        bucket = done_by_hour.setdefault(key, {})
        bucket[hour] = bucket.get(hour, 0) + 1

    full_hours = duration_s // 3600
    hourly: dict[str, dict[str, int]] = {}
    for key in sorted(counts):
        values = [done_by_hour.get(key, {}).get(hour, 0) for hour in range(full_hours)]
        hourly[key] = {"min": min(values) if values else 0, "p10": _nearest_rank_p10(values), "hours": full_hours}
    completed_total = {key: int(counts[key]["completed"]) for key in sorted(counts)}

    manifest_raw = Path(release_manifest).read_bytes()
    manifest = json.loads(manifest_raw.decode("utf-8"))
    daemon = (manifest.get("components") or {}).get("daemon") or {}
    return BaselineStats(
        platform=platform,
        artifact_id=_sha256_bytes(manifest_raw),
        daemon_implementation=str(daemon.get("implementation") or ""),
        duration_s=duration_s,
        snapshot_interval_s=interval_s,
        max_snapshot_gap_s=max_gap_s,
        rss_peak_kb=int(resources["peak_kb"]),
        rss_steady_median_kb=int(round(resources["steady_kb"])),
        rss_steady_slope_kb_per_h=float(resources["slope_kb_per_h"]),
        hourly_done=hourly,
        completed_total=completed_total,
    )


def validate_baseline(stats: BaselineStats, *, acceptance_path: Path) -> list[str]:
    """基線違規清單（空清單即可用）；時長與係數一律讀 workload（§15.11.4 唯一來源）。"""
    wl = workload(acceptance_path)
    problems: list[str] = []
    if stats.daemon_implementation != "python":
        problems.append(f"daemon_implementation={stats.daemon_implementation!r}，基線必須為 python")
    if stats.duration_s < int(wl["min_continuous_duration_s"]):
        problems.append(f"duration_s={stats.duration_s} 小於 min_continuous_duration_s={wl['min_continuous_duration_s']}")
    # OD-107：超出 factor × interval 不超過 observation_gap_tolerance_s 視為量測誤差
    limit = (float(wl["max_observation_gap_factor"]) * stats.snapshot_interval_s
             + float(wl["observation_gap_tolerance_s"]))
    if stats.max_snapshot_gap_s > limit:
        problems.append(f"snapshot gap {stats.max_snapshot_gap_s}s 超過上限 {limit:g}s"
                        f"（{wl['max_observation_gap_factor']}×{stats.snapshot_interval_s}s"
                        f"＋容差 {wl['observation_gap_tolerance_s']}s；不得拼接 segments）")
    for key in sorted(stats.hourly_done):
        if int(stats.hourly_done[key]["min"]) == 0:
            problems.append(f"{key} 有完整小時 completed 為 0（load stop）")
    return problems


# --------------------------------------------------------------------------- #
# 提案
# --------------------------------------------------------------------------- #
def _interface_problems(thresholds: Any, *, label: str) -> list[str]:
    """延後項的 per_platform 形狀（平台集合與每平台欄位集合）必須與 PER_PLATFORM_FIELDS 完全相同。"""
    if not isinstance(thresholds, Mapping):
        return [f"{label}: thresholds 必須是物件"]
    problems: list[str] = []
    for key in DEFERRED_KEYS:
        item = thresholds.get(key)
        per = item.get("per_platform") if isinstance(item, Mapping) else None
        if not isinstance(per, Mapping):
            problems.append(f"{label} missing thresholds.{key}.per_platform")
            continue
        for extra in sorted(set(per) - set(PLATFORMS)):
            problems.append(f"{label} unexpected thresholds.{key}.per_platform.{extra}")
        expected = set(PER_PLATFORM_FIELDS[key])
        for platform in PLATFORMS:
            fields = per.get(platform)
            if not isinstance(fields, Mapping):
                problems.append(f"{label} missing thresholds.{key}.per_platform.{platform}")
                continue
            for field in sorted(expected - set(fields)):
                problems.append(f"{label} missing thresholds.{key}.per_platform.{platform}.{field}")
            for field in sorted(set(fields) - expected):
                problems.append(f"{label} unexpected thresholds.{key}.per_platform.{platform}.{field}")
    return problems


def _override_problems(overrides: Mapping[str, Any]) -> list[str]:
    problems: list[str] = []
    for path in sorted(overrides):
        parts = path.split(".")
        valid = (
            len(parts) == 4
            and parts[0] in DEFERRED_KEYS
            and parts[1] == "per_platform"
            and parts[2] in PLATFORMS
            and parts[3] in PER_PLATFORM_FIELDS[parts[0]]
        )
        if not valid:
            problems.append(f"unknown override: {path}")
    return problems


def _read_baseline_gate(platform: str, path: Path) -> dict[str, Any]:
    """讀取單一平台基線 gate，核對平台、模式與判定；錯配即拒絕（不得把 Windows 基線當 Linux 用）。"""
    try:
        doc = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise ValueError(f"{platform} 基線 gate 無法讀取：{path}：{exc}") from exc
    if not isinstance(doc, dict):
        raise ValueError(f"{platform} 基線 gate 頂層必須是物件：{path}")
    problems: list[str] = []
    if doc.get("platform") != platform:
        problems.append(f"platform={doc.get('platform')!r}")
    if doc.get("mode") != "baseline":
        problems.append(f"mode={doc.get('mode')!r}")
    if doc.get("baseline_result") != "PASS":
        problems.append(f"baseline_result={doc.get('baseline_result')!r}")
    if problems:
        raise ValueError(f"{platform} 基線 gate 不符（{'；'.join(problems)}），拒絕提案")
    return doc


def propose(linux: BaselineStats, windows: BaselineStats, *, baseline_gates: Mapping[str, Path],
            acceptance_path: Path = DEFAULT_ACCEPTANCE, generated_at: str | None = None) -> dict[str, Any]:
    """依 PROPOSAL_RULES 的固定公式產生凍結提案（不讀取門檻檔的延後項內容）。

    拒絕：統計 platform 標籤與位置不符、任一統計有基線違規、基線 gate 的平台／模式／判定錯配。
    """
    stats = {"linux": linux, "windows": windows}
    for platform in PLATFORMS:
        if platform not in baseline_gates:
            raise ValueError(f"缺少 {platform} 基線 gate 路徑")
        if stats[platform].platform != platform:
            raise ValueError(f"{platform} 位置的統計 platform={stats[platform].platform!r}，兩平台統計不得互換")
    problems = [f"{platform}: {problem}" for platform in PLATFORMS
                for problem in validate_baseline(stats[platform], acceptance_path=acceptance_path)]
    if problems:
        raise ValueError("基線統計違規，拒絕提案：" + "；".join(problems))
    docs = {platform: _read_baseline_gate(platform, Path(baseline_gates[platform])) for platform in PLATFORMS}

    interval = max(linux.snapshot_interval_s, windows.snapshot_interval_s)
    per: dict[str, dict[str, dict[str, Any]]] = {key: {} for key in DEFERRED_KEYS}
    for platform in PLATFORMS:
        base = stats[platform]
        per["resources"][platform] = {
            "rss_peak_kb": _ceil_scaled(base.rss_peak_kb, 5, 4),
            "rss_steady_kb": _ceil_scaled(base.rss_steady_median_kb, 5, 4),
            "rss_slope_kb_per_h": max(math.ceil(2 * base.rss_steady_slope_kb_per_h), 256),
        }
        per["min_effective_load"][platform] = {
            "min_completed_per_board_source": {
                key: max(1, total // 2) for key, total in sorted(base.completed_total.items())
            },
            "max_idle_gap_s": 3600,
        }
        per["comparison_uncertainty"][platform] = {
            "error_rate_abs_tolerance": 0.002,
            "throughput_ratio_tolerance": 0.02,
            "stuck_s_tolerance": interval,
            "max_reruns": 1,
        }

    proposal: dict[str, Any] = {
        "thresholds": {key: {"per_platform": per[key]} for key in DEFERRED_KEYS},
        "baseline_artifacts": {
            platform: {
                "artifact_id": stats[platform].artifact_id,
                "release_gate_sha256": _sha256_file(Path(baseline_gates[platform])),
            }
            for platform in PLATFORMS
        },
        "proposal_rules": dict(PROPOSAL_RULES),
        "generated_at": generated_at or _now_iso(),  # 可注入：測試以固定時點產生提案
        "acceptance_revision": _baseline_revision(docs),
    }
    proposal["proposal_sha256"] = _proposal_digest(proposal)
    problems = _interface_problems(proposal["thresholds"], label="proposal")
    if problems:
        raise ValueError("提案形狀與 PER_PLATFORM_FIELDS 不一致：" + "；".join(problems))
    return proposal


def _baseline_revision(docs: Mapping[str, Mapping[str, Any]]) -> str:
    revisions: set[str] = set()
    for platform in PLATFORMS:
        revision = (docs[platform].get("acceptance") or {}).get("revision")
        if not isinstance(revision, str) or not revision:
            raise ValueError(f"{platform} 基線 gate 缺 acceptance.revision")
        revisions.add(revision)
    if len(revisions) != 1:
        raise ValueError(f"兩平台基線 gate 的 acceptance.revision 不一致：{sorted(revisions)}")
    return revisions.pop()


# --------------------------------------------------------------------------- #
# 凍結
# --------------------------------------------------------------------------- #
def _cell(value: Any) -> str:
    """Markdown 表格儲存格：換行改空白、管線字元跳脫，避免破壞列結構。"""
    return str(value).replace("\r", " ").replace("\n", " ").replace("|", "\\|")


def _addenda_row(*, decision_id: str, approved_by: str, day: str, revision: str, proposal_sha: str,
                 override_keys: set[str]) -> str:
    keys_text = ", ".join(sorted(override_keys)) or "無"
    detail = (f"approved_by={approved_by}；revision={revision}；proposal_sha256={proposal_sha}；"
              f"overrides={keys_text}")
    return "| " + " | ".join([_cell(decision_id), ADDENDA_TOPIC, day, _cell(detail)]) + " |"


def _addenda_has_row(addenda_path: Path, decision_id: str, proposal_sha: str) -> bool:
    path = Path(addenda_path)
    if not path.is_file():
        return False
    prefix = f"| {_cell(decision_id)} | {ADDENDA_TOPIC} |"
    return any(line.startswith(prefix) and f"proposal_sha256={proposal_sha}" in line
               for line in path.read_text(encoding="utf-8").splitlines())


def _check_appendable(addenda_path: Path) -> None:
    """改寫門檻檔之前先確認附加列可寫，避免門檻已凍結卻寫不進紀錄。"""
    addenda_path.parent.mkdir(parents=True, exist_ok=True)
    with addenda_path.open("a", encoding="utf-8"):
        pass


def _append_addenda(addenda_path: Path, row: str) -> None:
    text = addenda_path.read_text(encoding="utf-8") if addenda_path.is_file() else ""
    prefix = "" if (not text or text.endswith("\n")) else "\n"
    addenda_path.parent.mkdir(parents=True, exist_ok=True)
    with addenda_path.open("a", encoding="utf-8", newline="\n") as stream:
        stream.write(prefix + row + "\n")


def _freeze_report(*, revision: str, acceptance_sha: str, values: Mapping[str, Mapping[str, Any]]) -> dict[str, Any]:
    deferred = {key: copy.deepcopy(values[key]) for key in DEFERRED_KEYS}
    first = deferred[DEFERRED_KEYS[0]]
    return {
        "thresholds": deferred,
        "revision": revision,
        "acceptance_sha256": acceptance_sha,
        "frozen_at": first["frozen_at"],
        "baseline_evidence": copy.deepcopy(first["baseline_evidence"]),
        "requires_baseline_gate_rerun": True,
    }


def _baseline_evidence(platform: str, *, stage0_index: Path, evidence_root: Path, acceptance_sha: str,
                       proposal: Mapping[str, Any], now: dt.datetime) -> dict[str, str]:
    item_id = BASELINE_ITEMS[platform]
    item, problems = _verify_index_item(stage0_index, item_id, root=evidence_root)
    if problems or item is None:
        raise Od09Error("HARNESS_OD09_BASELINE_INVALID", [f"{item_id}: {p}" for p in problems or ["item_missing"]])

    gate_path = Path(evidence_root) / item["artifact_path"]
    raw = gate_path.read_bytes()
    issues: list[str] = []
    try:
        doc = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        doc = {}
        issues.append("release-gate.json 無法解析")
    if doc.get("mode") != "baseline":
        issues.append(f"mode={doc.get('mode')!r}，必須為 baseline")
    if doc.get("platform") != platform:
        issues.append(f"platform={doc.get('platform')!r}，必須為 {platform}")
    if doc.get("baseline_result") != "PASS":
        issues.append(f"baseline_result={doc.get('baseline_result')!r}，必須為 PASS")
    if (doc.get("acceptance") or {}).get("sha256") != acceptance_sha:
        issues.append("acceptance.sha256 與現行門檻檔不符（基線須以凍結前同一 revision 判定）")
    ended = _parse_iso((doc.get("run") or {}).get("ended_at_utc"))
    if ended is None:
        issues.append("run.ended_at_utc 缺漏")
    elif ended >= now:
        issues.append("run.ended_at_utc 不早於凍結時點")
    expected_sha = ((proposal.get("baseline_artifacts") or {}).get(platform) or {}).get("release_gate_sha256")
    if expected_sha != _sha256_bytes(raw):
        issues.append("proposal.baseline_artifacts 的 release_gate_sha256 與基線檔不符")
    if issues:
        raise Od09Error("HARNESS_OD09_BASELINE_INVALID", [f"{item_id}: {msg}" for msg in issues])
    return {"item_id": item_id, "artifact_path": item["artifact_path"], "sha256": item["sha256"]}


def freeze(acceptance_path: Path, proposal: dict, *, decision_id: str, approved_by: str, overrides: Mapping[str, Any],
           stage0_index: Path, evidence_root: Path, ledger_path: Path = LEDGER_PATH, addenda_path: Path, now: str) -> dict:
    """一次凍結兩平台延後項。守門失敗皆不改寫門檻檔與 addenda。

    門檻檔已凍結但附加列寫入失敗（中斷）時，以同一份提案與 decision_id 重跑會補寫附加列並回傳同一份報告；
    其他已凍結情況一律 `HARNESS_OD09_TOO_LATE`。
    """
    acceptance_path = Path(acceptance_path)
    addenda_path = Path(addenda_path)
    ledger_path = Path(ledger_path)
    now_dt = _require_iso(now, name="now")
    overrides = dict(overrides or {})
    if not ledger_path.is_file():
        raise ValueError(f"候選長跑登記 ledger 不存在，無法核對時序：{ledger_path}")
    with _ledger_lock(ledger_path):
        return _freeze_locked(
            acceptance_path, proposal, decision_id=decision_id, approved_by=approved_by, overrides=overrides,
            stage0_index=Path(stage0_index), evidence_root=Path(evidence_root), ledger_path=ledger_path,
            addenda_path=addenda_path, now_dt=now_dt,
        )


def _resume_frozen(acceptance_path: Path, content: Mapping[str, Any], proposal: Mapping[str, Any], *,
                   decision_id: str, addenda_path: Path, already: list[str]) -> dict[str, Any]:
    thresholds = content["thresholds"]
    proposal_sha = proposal.get("proposal_sha256")
    items = {key: thresholds[key] for key in DEFERRED_KEYS if isinstance(thresholds.get(key), Mapping)}
    recoverable = (
        len(already) == len(DEFERRED_KEYS)
        and isinstance(proposal_sha, str)
        and _proposal_digest(proposal) == proposal_sha
        and all(items[key].get("decision_id") == decision_id and items[key].get("proposal_sha256") == proposal_sha
                for key in DEFERRED_KEYS)
        and not _addenda_has_row(addenda_path, decision_id, proposal_sha)
    )
    if not recoverable:
        raise Od09Error("HARNESS_OD09_TOO_LATE", [f"{key} 已凍結" for key in already])
    gate.load_acceptance(acceptance_path)
    first = items[DEFERRED_KEYS[0]]
    frozen_day = _require_iso(first["frozen_at"], name="frozen_at").astimezone(dt.timezone.utc).date().isoformat()
    override_keys = {path for key in DEFERRED_KEYS for path in (items[key].get("overrides") or {})}
    _append_addenda(addenda_path, _addenda_row(
        decision_id=decision_id, approved_by=str(first.get("approved_by", "")), day=frozen_day,
        revision=str(content["revision"]), proposal_sha=str(proposal_sha), override_keys=override_keys,
    ))
    return _freeze_report(revision=str(content["revision"]), acceptance_sha=_sha256_file(acceptance_path), values=items)


def _freeze_locked(acceptance_path: Path, proposal: dict, *, decision_id: str, approved_by: str,
                   overrides: dict[str, Any], stage0_index: Path, evidence_root: Path, ledger_path: Path,
                   addenda_path: Path, now_dt: dt.datetime) -> dict[str, Any]:
    raw = acceptance_path.read_bytes()
    content = yaml.safe_load(raw.decode("utf-8"))
    if not isinstance(content, dict):
        raise ValueError(f"門檻檔頂層必須是物件：{acceptance_path}")
    thresholds = content.get("thresholds") or {}
    frozen_at = now_dt.astimezone(dt.timezone.utc).isoformat(timespec="seconds")

    # 1. 時序：ledger 有任何非空白行（可解析與否皆算）即拒絕；已凍結者僅能做同一提案的中斷重試
    ledger = _ledger_lines(ledger_path)
    if ledger:
        raise Od09Error("HARNESS_OD09_TOO_LATE", [f"候選長跑登記已有 {len(ledger)} 筆（ledger 非空）"])
    already = [key for key in DEFERRED_KEYS if isinstance(thresholds.get(key), Mapping)
               and thresholds[key].get("status") == "frozen"]
    if already:
        return _resume_frozen(acceptance_path, content, proposal, decision_id=decision_id,
                              addenda_path=addenda_path, already=already)

    # 2. 介面一致性（門檻檔、提案、overrides）
    problems = (
        _interface_problems(thresholds, label="acceptance")
        + _interface_problems(proposal.get("thresholds"), label="proposal")
        + _override_problems(overrides)
    )
    if problems:
        raise Od09Error("HARNESS_OD09_BASELINE_INVALID", problems)

    # 3. 提案完整性與時點（凍結時點不得早於提案產生時間，防止回填）
    if proposal.get("proposal_sha256") != _proposal_digest(proposal):
        raise Od09Error("HARNESS_OD09_BASELINE_INVALID", ["proposal_sha256 與提案內容不符"])
    if proposal.get("acceptance_revision") != content.get("revision"):
        raise Od09Error("HARNESS_OD09_BASELINE_INVALID", [
            f"proposal.acceptance_revision={proposal.get('acceptance_revision')!r} 與現行 revision "
            f"{content.get('revision')!r} 不符"
        ])
    generated = _parse_iso(proposal.get("generated_at"))
    if generated is None:
        raise Od09Error("HARNESS_OD09_BASELINE_INVALID", ["proposal.generated_at 缺漏或不是 ISO 8601"])
    if now_dt < generated:
        raise Od09Error("HARNESS_OD09_BASELINE_INVALID", [
            f"now 早於 proposal.generated_at（{proposal['generated_at']}），凍結時點不得回填"
        ])

    # 4. 基線證據（只讀 Stage 0 證據索引）
    acceptance_sha = _sha256_bytes(raw)
    evidence = {
        platform: _baseline_evidence(platform, stage0_index=stage0_index, evidence_root=evidence_root,
                                     acceptance_sha=acceptance_sha, proposal=proposal, now=now_dt)
        for platform in PLATFORMS
    }

    # 5. 改寫：只碰三個延後項與 revision
    new = copy.deepcopy(content)
    for key in DEFERRED_KEYS:
        values = copy.deepcopy(proposal["thresholds"][key]["per_platform"])
        key_overrides = {path: value for path, value in overrides.items() if path.split(".")[0] == key}
        for path, value in key_overrides.items():
            _, _, platform, field = path.split(".")
            values[platform][field] = copy.deepcopy(value)
        item = new["thresholds"][key]
        item["status"] = "frozen"
        item["frozen_at"] = frozen_at
        item["decision_id"] = decision_id
        item["approved_by"] = approved_by
        item["overrides"] = copy.deepcopy(key_overrides)
        item["proposal_sha256"] = proposal["proposal_sha256"]
        item["baseline_evidence"] = copy.deepcopy(evidence)
        item["per_platform"] = values

    day = now_dt.astimezone(dt.timezone.utc).date().isoformat()
    previous = str(content.get("revision"))
    same_day, _, suffix = previous.rpartition(".")
    number = int(suffix) + 1 if same_day == day and suffix.isdigit() else 1
    new["revision"] = f"{day}.{number}"

    # 6. 附加列內容與可寫性先行確認；暫存檔以 gate 的 schema 驗證，通過才替換正式門檻檔
    row = _addenda_row(
        decision_id=decision_id, approved_by=approved_by, day=day, revision=str(new["revision"]),
        proposal_sha=str(proposal["proposal_sha256"]), override_keys=set(overrides),
    )
    _check_appendable(addenda_path)
    temp = acceptance_path.with_name(acceptance_path.name + ".od09-tmp")
    with temp.open("w", encoding="utf-8", newline="\n") as stream:
        stream.write(yaml.safe_dump(new, sort_keys=False, allow_unicode=True))
    try:
        gate.load_acceptance(temp)
    except ValueError:
        temp.unlink(missing_ok=True)
        raise
    os.replace(temp, acceptance_path)
    acceptance_sha_after = _sha256_file(acceptance_path)

    # 7. 附加列（只追加一列）。若此步失敗，門檻檔已凍結；同一提案重跑會依 _resume_frozen 補寫
    _append_addenda(addenda_path, row)
    return _freeze_report(revision=str(new["revision"]), acceptance_sha=acceptance_sha_after,
                          values=new["thresholds"])


def check_frozen_before(acceptance_path: Path, run_started_at: str) -> list[str]:
    """回傳違規清單（空清單即通過）：延後項須已凍結、凍結時點早於 run 起點、欄位完整、schema 有效。"""
    started = _require_iso(run_started_at, name="run_started_at")
    acceptance_path = Path(acceptance_path)
    try:
        content = yaml.safe_load(acceptance_path.read_bytes().decode("utf-8"))
    except (UnicodeDecodeError, yaml.YAMLError) as exc:
        return [f"acceptance schema invalid: 門檻檔無法解析：{exc}"]
    if not isinstance(content, dict):
        return ["acceptance schema invalid: 門檻檔頂層必須是物件"]
    thresholds = content.get("thresholds") or {}

    violations: list[str] = []
    for key in DEFERRED_KEYS:
        item = thresholds.get(key) if isinstance(thresholds.get(key), Mapping) else {}
        if item.get("status") != "frozen":
            violations.append(f"{key} not frozen")
            continue
        frozen_at = _parse_iso(item.get("frozen_at"))
        if frozen_at is None:
            violations.append(f"{key} frozen_at missing")
        elif frozen_at >= started:
            violations.append(f"{key} frozen after run start")
        per = item.get("per_platform") if isinstance(item.get("per_platform"), Mapping) else {}
        for platform in PLATFORMS:
            fields = per.get(platform) if isinstance(per.get(platform), Mapping) else {}
            for field in PER_PLATFORM_FIELDS[key]:
                if fields.get(field) is None:
                    violations.append(f"{key}.per_platform.{platform}.{field} missing")
    try:
        gate.load_acceptance(acceptance_path)
    except ValueError as exc:
        violations.append(f"acceptance schema invalid: {exc}")
    return violations


def register_candidate_start(acceptance_path: Path, *, item_id: str, platform: str, run_id: str, started_at: str,
                             ledger_path: Path = LEDGER_PATH, history_sha256: str | None = None,
                             history_records: int | None = None,
                             checkpoint_file: Path | None = None) -> dict[str, Any]:
    """候選長跑開跑前登記；成功回傳 `record` 與更新後的 `ledger_checkpoint`。

    `checkpoint_file` 與 `history_sha256`／`history_records` 二擇一。檢查點檔為 JSON，含 format_version、
    ledger_path（絕對路徑）、sha256 與 records；在 ledger 鎖內讀取並核對帳本全文後才追加。舊的明確 SHA／筆數
    介面保留。首次使用 OD-109 歷史時以既有 SHA 與兩筆為第一個檢查點；成功後回傳格式為
    `{"record": {...}, "ledger_checkpoint": {"sha256": "<小寫 SHA-256>", "records": <整數>}}`，
    檢查點模式會在 append fsync 後，以同目錄 tmp、fsync 與 `os.replace` 原子更新檢查點。呼叫端須保存新檢查點
    並供下一次 registration 及 T15／T14B consumer 使用。取鎖前 registration 與 consumer 讀檢查點共用有界重讀 helper，
    最多 `CHECKPOINT_READ_MAX_ATTEMPTS` 次；讀取期間遇到合法檢查點原子替換或鎖檔首次建立時，會重取身分並重新讀取。
    若呼叫在等待鎖期間看到 ledger inode 改變，或檢查點無法以舊
    檢查點涵蓋的完整帳本前綴證明只向前推進，便拒收。CLI 成功 JSON 具有相同的 `record`、`ledger_checkpoint` 欄位。

    ledger、sidecar 鎖與 checkpoint-file 都必須位於非連結路徑，且各自是 `st_nlink == 1` 的獨立一般檔案。
    開啟鎖、帳本或檢查點時不跟隨符號連結／reparse point，並以 lstat、fstat、路徑及父目錄 inode 快照核對；
    取得鎖後、讀寫前以及檢查點替換前重新驗證。偵測到連結、硬連結、路徑別名或檔案／父目錄替換時一律拒收。
    ledger 檔名以 `.ndjson` 結尾，檢查點呼叫端及 resolve 後的檔名都以 `.od09-checkpoint.json` 結尾；後綴用
    casefold 比對。檢查點原子更新以 O_EXCL 建立同目錄唯一 `.tmp` 暫存檔，僅以 `os.replace` 取代檢查點，替換前核對
    檢查點仍為快照中的 inode、tmp 仍為本次建立的 inode。缺少 ledger 或檢查點、ledger 與完整檢查點不符、截短或
    重複 run_id 均拒絕且不追加。查重、檢查點核對、凍結檢查與 append 在同一把 ledger 鎖內完成；append 後 flush 與 fsync。
    Windows 的 `os.replace` 若回報共享／存取衝突（winerror 5 或 32），會在鎖內指數退避最多嘗試 7 次（含首次，最多重試 6 次），退避等待合計至多 4.7 秒；用盡後保留已 fsync 的帳本列與舊檢查點，回報新 SHA、筆數及 run_id，並清理本次仍由工具持有的暫存檔。
    正式帳本位置及檢查點保存由 T6／T14B
    透過 checkout 外的 manifest 或 run context 提供，本工具不選擇或建立正式帳本位置。寫入 ledger 的 `started_at`
    必須是含時區 ISO 8601；原字串原樣寫入。`now`、`run_started_at` 等其他 P2 參數維持原解析語意。
    """
    if item_id not in CANDIDATE_LONGRUN_ITEMS:
        raise ValueError(f"未知候選長跑項目：{item_id}")
    if CANDIDATE_LONGRUN_ITEMS[item_id] != platform:
        raise ValueError(f"{item_id} 只能登記於 {CANDIDATE_LONGRUN_ITEMS[item_id]}，不得登記於 {platform}")
    if not isinstance(run_id, str) or not run_id.strip():
        raise ValueError("run_id 必須是非空字串")
    _require_aware_iso(started_at, name="started_at")
    has_sha = history_sha256 is not None
    has_records = history_records is not None
    if checkpoint_file is not None and (has_sha or has_records):
        raise ValueError("--checkpoint-file 與 --history-sha256／--history-records 必須二擇一")
    if checkpoint_file is None and has_sha != has_records:
        raise ValueError("--history-sha256 與 --history-records 必須同時提供")
    if checkpoint_file is not None:
        snapshots = capture_candidate_path_snapshots(
            ledger_path,
            checkpoint_file=checkpoint_file,
            allow_missing_ledger=False,
            allow_missing_checkpoint=False,
        )
        ledger_path = snapshots.ledger.path
        checkpoint_path = snapshots.checkpoint.path if snapshots.checkpoint is not None else None
        checkpoint_anchor, snapshots = read_candidate_checkpoint_with_snapshots(
            checkpoint_path,
            ledger_path=ledger_path,
            _snapshots=snapshots,
        )
    else:
        ledger_path = _resolve_ledger_path(ledger_path, allow_missing=False)
        checkpoint_path = None
        checkpoint_anchor = None
        snapshots = capture_candidate_path_snapshots(ledger_path, allow_missing_ledger=False)
    with _ledger_lock(ledger_path) as lock_id:
        snapshots = _replace_lock_snapshot(
            snapshots,
            lock_id,
            checkpoint_anchor=checkpoint_anchor,
        )
        _revalidate_candidate_paths(snapshots)
        if checkpoint_path is not None:
            checkpoint = read_candidate_checkpoint(
                checkpoint_path,
                ledger_path=ledger_path,
                _snapshots=snapshots,
            )
            history_sha256 = checkpoint["sha256"]
            history_records = checkpoint["records"]
        existing_rows = read_candidate_ledger(
            ledger_path,
            history_sha256=history_sha256,
            history_records=history_records,
            _snapshots=snapshots,
        )
        _revalidate_candidate_paths(snapshots)
        seen = {str(row["run_id"]) for row in existing_rows}
        if run_id in seen:
            raise ValueError(f"run_id 已登記：{run_id}")

        violations = check_frozen_before(acceptance_path, started_at)
        if violations:
            raise Od09Error("HARNESS_OD09_NOT_FROZEN", violations)

        content, meta = gate.load_acceptance(Path(acceptance_path))
        record = {
            "item_id": item_id,
            "platform": platform,
            "run_id": run_id,
            "started_at": started_at,
            "acceptance_revision": content["revision"],
            "acceptance_sha256": meta["sha256"],
        }
        line = (json.dumps(record, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
        _revalidate_candidate_paths(snapshots)
        _write_verified_append(snapshots.ledger, line, label="候選開跑 ledger")
        new_ledger_raw = _read_verified_bytes(snapshots.ledger, label="候選開跑 ledger")
        new_ledger_sha256 = _sha256_bytes(new_ledger_raw)
        new_ledger_records = len(existing_rows) + 1
        if checkpoint_path is not None:
            _revalidate_candidate_paths(snapshots)
            updated_checkpoint = _replace_checkpoint(
                checkpoint_path,
                ledger_path,
                new_ledger_sha256,
                new_ledger_records,
                run_id,
                snapshots=snapshots,
            )
            snapshots = dataclass_replace(snapshots, checkpoint=updated_checkpoint)
        _revalidate_candidate_paths(snapshots)
    return {
        "record": record,
        "ledger_checkpoint": {"sha256": new_ledger_sha256, "records": new_ledger_records},
    }


# --------------------------------------------------------------------------- #
# CLI
# --------------------------------------------------------------------------- #
def _stats_from_json(path: Path) -> BaselineStats:
    return BaselineStats(**json.loads(Path(path).read_text(encoding="utf-8")))


def _parse_pairs(values: list[str] | None, *, name: str) -> dict[str, str]:
    pairs: dict[str, str] = {}
    for value in values or []:
        key, sep, rest = value.partition("=")
        if not sep or not key:
            raise ValueError(f"{name} 格式應為 KEY=VALUE：{value!r}")
        pairs[key] = rest
    return pairs


def _parse_override_value(raw: str) -> Any:
    try:
        return json.loads(raw)
    except ValueError:
        return raw


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="python3 -m realhw.acceptance.od09_freeze",
                                     description="OD-09 延後項凍結工具與候選長跑開跑登記（P2-T16）")
    sub = parser.add_subparsers(dest="command", required=True)

    p_stats = sub.add_parser("stats", help="由單一平台基線 case 目錄計算統計並檢查違規（違規不寫出）")
    p_stats.add_argument("--case-dir", required=True, type=Path)
    p_stats.add_argument("--platform", required=True, choices=PLATFORMS)
    p_stats.add_argument("--release-manifest", required=True, type=Path)
    p_stats.add_argument("--out", required=True, type=Path)

    p_propose = sub.add_parser("propose", help="依固定公式由兩平台統計產生提案")
    p_propose.add_argument("--linux-stats", required=True, type=Path, help="stats --out 產生的 JSON 檔")
    p_propose.add_argument("--windows-stats", required=True, type=Path, help="stats --out 產生的 JSON 檔")
    p_propose.add_argument("--baseline-gate", action="append", default=[], metavar="PLATFORM=PATH", required=True)
    p_propose.add_argument("--out", required=True, type=Path)

    p_freeze = sub.add_parser("freeze", help="一次凍結兩平台延後項")
    p_freeze.add_argument("--acceptance", required=True, type=Path)
    p_freeze.add_argument("--proposal", required=True, type=Path)
    p_freeze.add_argument("--decision-id", required=True)
    p_freeze.add_argument("--approved-by", required=True)
    p_freeze.add_argument("--set", action="append", default=[], metavar="PATH=VALUE",
                          help="覆寫單一欄位，例如 resources.per_platform.linux.rss_peak_kb=60000")
    p_freeze.add_argument("--stage0-index", required=True, type=Path)
    p_freeze.add_argument("--evidence-root", required=True, type=Path)
    p_freeze.add_argument("--ledger", type=Path, default=LEDGER_PATH)
    p_freeze.add_argument("--addenda", required=True, type=Path)
    p_freeze.add_argument("--now", default=None, help="凍結時點（ISO 8601，預設現在 UTC）")
    p_freeze.add_argument("--out", required=True, type=Path)

    p_check = sub.add_parser("check", help="檢查延後項是否於 run 起點前凍結且完整")
    p_check.add_argument("--acceptance", required=True, type=Path)
    p_check.add_argument("--run-started-at", required=True)

    p_init = sub.add_parser("init-candidate-ledger", help="一次性建立 OD-109 候選帳本與初始檢查點")
    p_init.add_argument("--ledger", required=True, type=Path)
    p_init.add_argument("--checkpoint-file", required=True, type=Path)

    p_register = sub.add_parser("register-candidate", help="候選長跑開跑前登記")
    p_register.add_argument("--acceptance", required=True, type=Path)
    p_register.add_argument("--item", required=True)
    p_register.add_argument("--platform", required=True, choices=PLATFORMS)
    p_register.add_argument("--run-id", required=True)
    p_register.add_argument("--started-at", required=True)
    p_register.add_argument("--ledger", type=Path, default=LEDGER_PATH)
    p_register.add_argument("--history-sha256")
    p_register.add_argument("--history-records", type=int)
    p_register.add_argument("--checkpoint-file", type=Path)
    return parser


def _emit(value: Mapping[str, Any]) -> None:
    print(json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True))


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        if args.command == "stats":
            stats = baseline_stats(args.case_dir, platform=args.platform, release_manifest=args.release_manifest)
            problems = validate_baseline(stats, acceptance_path=DEFAULT_ACCEPTANCE)
            if problems:
                # 違規統計不寫出，避免後續 propose 將其當成合格基線使用
                _emit({"ok": False, "violations": problems})
                return 1
            _write_compact_json(args.out, asdict(stats))
            _emit({"ok": True, "violations": [], "out": str(args.out)})
            return 0

        if args.command == "propose":
            linux_stats = _stats_from_json(args.linux_stats)
            windows_stats = _stats_from_json(args.windows_stats)
            problems = [f"{label}: {problem}"
                        for label, stats in (("linux", linux_stats), ("windows", windows_stats))
                        for problem in validate_baseline(stats, acceptance_path=DEFAULT_ACCEPTANCE)]
            if problems:
                _emit({"ok": False, "violations": problems})
                return 1
            gates = _parse_pairs(args.baseline_gate, name="--baseline-gate")
            unknown = sorted(set(gates) - set(PLATFORMS))
            if unknown:
                raise ValueError(f"--baseline-gate 含未知平台：{unknown}")
            proposal = propose(linux_stats, windows_stats,
                               baseline_gates={key: Path(value) for key, value in gates.items()})
            _write_compact_json(args.out, proposal)
            _emit({"ok": True, "proposal_sha256": proposal["proposal_sha256"], "out": str(args.out)})
            return 0

        if args.command == "freeze":
            proposal = json.loads(Path(args.proposal).read_text(encoding="utf-8"))
            overrides = {path: _parse_override_value(raw)
                         for path, raw in _parse_pairs(args.set, name="--set").items()}
            now = args.now or _now_iso()
            report = freeze(args.acceptance, proposal, decision_id=args.decision_id, approved_by=args.approved_by,
                            overrides=overrides, stage0_index=args.stage0_index, evidence_root=args.evidence_root,
                            ledger_path=args.ledger, addenda_path=args.addenda, now=now)
            _write_compact_json(args.out, report)
            _emit({"ok": True, "revision": report["revision"], "out": str(args.out)})
            return 0

        if args.command == "check":
            violations = check_frozen_before(args.acceptance, args.run_started_at)
            _emit({"ok": not violations, "violations": violations})
            return 1 if violations else 0

        if args.command == "init-candidate-ledger":
            initialized = init_candidate_ledger(args.ledger, args.checkpoint_file)
            _emit({"ok": True, "checkpoint_file": str(args.checkpoint_file), **initialized})
            return 0

        if args.command == "register-candidate":
            registration = register_candidate_start(args.acceptance, item_id=args.item, platform=args.platform,
                                                   run_id=args.run_id, started_at=args.started_at,
                                                   ledger_path=args.ledger, history_sha256=args.history_sha256,
                                                   history_records=args.history_records,
                                                   checkpoint_file=args.checkpoint_file)
            _emit({"ok": True, **registration})
            return 0
    except Od09Error as exc:
        _emit({"ok": False, "reason_code": exc.code, "detail": exc.detail})
        return 5
    except (ValueError, KeyError, TypeError, OSError, yaml.YAMLError) as exc:
        print(f"od09_freeze 參數或輸入錯誤：{exc}", file=sys.stderr)
        return 2
    raise AssertionError(f"未知子命令：{args.command}")


if __name__ == "__main__":
    sys.exit(main())
