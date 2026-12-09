"""OD-87 斷路器豁免稽核與實際逐案結果快照記錄。"""
from __future__ import annotations

import hashlib
import importlib.util
import json
import pathlib
import subprocess
import sys

import pytest

# 本檔混合 memory_only 與 process_rpc（slice24 報告後處理以子程序實跑），模組層只放平台 marker（比照 tests/test_slice24_cases.py）
pytestmark = [pytest.mark.core_portable]

ROOT = pathlib.Path(__file__).resolve().parents[1]


def _load(name: str, relative: str):
    spec = importlib.util.spec_from_file_location(name, ROOT / relative)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@pytest.mark.memory_only
def test_od87_exemption_preserves_actual_s21_and_s22_breaker_states() -> None:
    freeze_module = _load("freeze_for_od87", "scripts/rust/freeze_slice_cases.py")
    breaker = _load("slice_breaker_od87", "scripts/rust/slice_breaker.py")
    breaker_dir = ROOT / "tests/acceptance/breaker"

    freeze21_path = breaker_dir / "slice_2.1.json"
    freeze21 = freeze_module.load_effective_freeze(freeze21_path)
    snapshots21 = [
        json.loads(line)
        for line in freeze21_path.with_name("slice_2.1.snapshots.ndjson").read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    state21 = breaker.gate_assessment(
        freeze21, snapshots21, today="2026-11-14", stage2_estimate_weeks=0.0,
    )
    assert state21["actual_verdict"] == "FAIL", state21
    assert state21["assessment"]["tripped"] is True, state21
    assert state21["gate_verdict"] == "OD-87_EXEMPT", state21
    assert state21["exemption"]["decision"] == "OD-87", state21

    freeze22_path = breaker_dir / "slice_2.2.json"
    freeze22 = freeze_module.load_effective_freeze(freeze22_path)
    snapshots22 = [
        json.loads(line)
        for line in freeze22_path.with_name("slice_2.2.snapshots.ndjson").read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    state22 = breaker.gate_assessment(
        freeze22, snapshots22, today="2026-11-14", stage2_estimate_weeks=0.0,
    )
    assert state22["actual_verdict"] == "INSUFFICIENT", state22
    assert state22["assessment"]["insufficient_evidence"] is True, state22
    assert state22["gate_verdict"] == "OD-87_EXEMPT", state22

    od02 = breaker.gate_assessment(
        freeze21, snapshots21, today="2026-11-14", stage2_estimate_weeks=30.0,
    )
    assert od02["actual_verdict"] == "FAIL", od02
    assert od02["gate_verdict"] == "FAIL", od02


@pytest.mark.memory_only
def test_record_snapshot_computes_frozen_rate_and_results_hash(tmp_path: pathlib.Path, capsys, monkeypatch) -> None:
    breaker = _load("slice_breaker_snapshot_record", "scripts/rust/slice_breaker.py")
    monkeypatch.setattr(breaker, "_today_utc", lambda: "2026-11-14")
    freeze = {
        "schema_version": 1,
        "slice": "2.4",
        "denominator": 3,
        "required_case_ids": ["case-a", "case-b", "case-c"],
        "window": {"start": "2026-11-08", "weeks": 3},
        "stage2_started_at": "2026-10-21",
    }
    freeze_path = tmp_path / "slice_2.4.json"
    freeze_path.write_text(json.dumps(freeze), encoding="utf-8")
    results_path = tmp_path / "case-verdicts.json"
    results_path.write_text(json.dumps({
        "rows": [
            {"case_id": "case-a", "status": "PASS"},
            {"case_id": "case-b", "status": "FAIL"},
        ],
        "rate": 1.0,
    }), encoding="utf-8")
    snapshots_path = tmp_path / "slice_2.4.snapshots.ndjson"

    args = [
        "record-snapshot", "--freeze", str(freeze_path), "--results", str(results_path),
        "--run-id", "gpx-final2-20261114", "--snapshots", str(snapshots_path),
    ]
    assert breaker.main(args) == 0
    capsys.readouterr()
    snapshot = json.loads(snapshots_path.read_text(encoding="utf-8"))
    assert snapshot["denominator"] == 3
    assert snapshot["passed"] == 1
    assert snapshot["rate"] == pytest.approx(1 / 3)
    assert snapshot["results_sha256"] == hashlib.sha256(results_path.read_bytes()).hexdigest()
    assert snapshot["run_id"] == "gpx-final2-20261114"
    assert snapshot["date"] == "2026-11-14"

    with pytest.raises(SystemExit) as exc:
        breaker.main(args + ["--rate", "1.0"])
    assert exc.value.code == 2


def _synthetic_s24_freeze(tmp_path: pathlib.Path) -> tuple[pathlib.Path, pathlib.Path, dict, list[dict]]:
    """合成的 2.4 凍結檔與快照（tmp_path）：窗口與真實 2.4 相同（2026-11-08 起 3 週），但不帶任何修訂檔。

    只驗斷路器機制，不依賴 repo 內真實 slice_2.4 凍結檔目前有沒有擁有者豁免（豁免裁決下達後真實檔會變，
    本夾具不應隨之轉紅）。
    """
    freeze = {
        "schema_version": 1,
        "slice": "2.4",
        "denominator": 4,
        "required_case_ids": ["case-a", "case-b", "case-c", "case-d"],
        "window": {"start": "2026-11-08", "weeks": 3},
        "stage2_started_at": "2026-10-21",
    }
    snapshots = [{"date": "2026-11-14", "denominator": 4, "passed": 1, "rate": 0.25,
                  "results_sha256": "0" * 64, "run_id": "synthetic-1"}]
    tmp_path.mkdir(parents=True, exist_ok=True)
    freeze_path = tmp_path / "slice_2.4.json"
    freeze_path.write_text(json.dumps(freeze), encoding="utf-8")
    snapshots_path = tmp_path / "slice_2.4.snapshots.ndjson"
    snapshots_path.write_text("".join(json.dumps(item) + "\n" for item in snapshots), encoding="utf-8")
    return freeze_path, snapshots_path, freeze, snapshots


@pytest.mark.memory_only
def test_s24_evaluate_gate_without_exemption_fails_closed_and_keeps_actual_state(tmp_path: pathlib.Path) -> None:
    """無豁免（合成凍結檔）：窗口結束後 evaluate-gate 必為 exit 3，且仍寫出 breaker.json 保留實際狀態（fail-closed、不丟判定值）。"""
    breaker = _load("slice_breaker_s24_plain", "scripts/rust/slice_breaker.py")
    freeze_path, snapshots_path, freeze, snapshots = _synthetic_s24_freeze(tmp_path)
    assert breaker.owner_breaker_exemption(freeze) is None
    for today in ("2026-11-29", "2026-12-08", "2026-12-09"):
        out = tmp_path / today / "breaker.json"
        rc = breaker.main(["evaluate-gate", "--freeze", str(freeze_path), "--snapshots", str(snapshots_path),
                           "--today", today, "--out", str(out)])
        assert rc == breaker.EXIT_INSUFFICIENT, (today, rc)
        state = json.loads(out.read_text(encoding="utf-8"))
        assert state["actual_verdict"] == "INSUFFICIENT" and state["gate_verdict"] == "INSUFFICIENT", state
        assert state["exemption"] is None and state["assessment"]["insufficient_evidence"] is True, state
        assert state["snapshot_count"] == len(snapshots) and state["denominator"] == 4, state
    # 凍結窗口尚未結束時仍是實際 PASS（與 main 模式一致）
    out = tmp_path / "window-open" / "breaker.json"
    rc = breaker.main(["evaluate-gate", "--freeze", str(freeze_path), "--snapshots", str(snapshots_path),
                       "--today", "2026-11-19", "--out", str(out)])
    assert rc == 0
    assert json.loads(out.read_text(encoding="utf-8"))["actual_verdict"] == "PASS"


@pytest.mark.memory_only
def test_s24_exemption_shows_exemption_and_keeps_actual_state() -> None:
    """有豁免（合成夾具，非真實裁決）：gate_verdict 為 OD-87_EXEMPT，同時保留實際 INSUFFICIENT 與豁免出處。

    用合成的 slice 2.1 凍結內容＋規則允許的 OD-87 豁免項，驗證「豁免只解除阻擋、不覆蓋實際值」的機制；
    不讀 repo 內 slice_2.4 凍結檔，豁免裁決之後它怎麼變都不影響本測試。
    """
    breaker = _load("slice_breaker_s24_exempt", "scripts/rust/slice_breaker.py")
    freeze = {
        "schema_version": 1, "slice": "2.1", "denominator": 4,
        "required_case_ids": ["case-a", "case-b", "case-c", "case-d"],
        "window": {"start": "2026-11-08", "weeks": 3}, "stage2_started_at": "2026-10-21",
        "amendments": [{"amendment": 1, "breaker_exemption": {
            "decision": "OD-87", "date": "2026-11-14", "slice": "2.1",
            "scope": "breaker_blocking_effect", "reason": "合成夾具"}}],
    }
    snapshots = [{"date": "2026-11-14", "denominator": 4, "passed": 1, "rate": 0.25}]
    state = breaker.gate_assessment(freeze, snapshots, today="2026-12-09", stage2_estimate_weeks=0.0)
    assert state["actual_verdict"] == "INSUFFICIENT", state
    assert state["gate_verdict"] == "OD-87_EXEMPT", state
    assert state["exemption"]["decision"] == "OD-87" and state["assessment"]["insufficient_evidence"] is True, state
    # 同一份合成資料拿掉豁免項 → 回到 fail-closed
    bare = dict(freeze, amendments=[])
    assert breaker.gate_assessment(bare, snapshots, today="2026-12-09",
                                   stage2_estimate_weeks=0.0)["gate_verdict"] == "INSUFFICIENT"


@pytest.mark.memory_only
def test_real_s24_freeze_is_structurally_consistent() -> None:
    """repo 內真實 slice_2.4 凍結檔只驗結構（可載入、分母與快照一致、可評估），不斷言有沒有豁免。"""
    freeze_module = _load("freeze_for_s24_struct", "scripts/rust/freeze_slice_cases.py")
    breaker = _load("slice_breaker_s24_struct", "scripts/rust/slice_breaker.py")
    freeze_path = ROOT / "tests/acceptance/breaker/slice_2.4.json"
    freeze = freeze_module.load_effective_freeze(freeze_path)
    assert freeze["slice"] == "2.4" and freeze["denominator"] == len(freeze["required_case_ids"])
    snapshots = [
        json.loads(line)
        for line in freeze_path.with_name("slice_2.4.snapshots.ndjson").read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    state = breaker.gate_assessment(freeze, snapshots, today="2026-12-09", stage2_estimate_weeks=0.0)
    assert state["slice"] == "2.4" and state["snapshot_count"] == len(snapshots), state
    assert state["actual_verdict"] in ("PASS", "FAIL", "INSUFFICIENT"), state
    assert state["gate_verdict"] in ("PASS", "FAIL", "INSUFFICIENT", "OD-87_EXEMPT"), state


@pytest.mark.memory_only
def test_slice24_exit_uses_evaluate_gate_for_breaker() -> None:
    """slice24_exit.sh 的斷路器列須走 evaluate-gate（與 p7_gate.sh 對 2.3 相同）並寫出 breaker.json。"""
    script = (ROOT / "scripts/rust/slice24_exit.sh").read_text(encoding="utf-8")
    start = script.index("run_logged slice-breaker ")
    block = script[start:script.index("\n", script.index("--out", start))]
    assert "slice_breaker.py evaluate-gate" in block and "slice_2.4.json" in block, block
    assert "--today" in block and "breaker.json" in block, block


def _run_slice24_report_postprocessor(tmp_path: pathlib.Path, *, breaker: dict | None, breaker_exit: str) -> str:
    """抽出 slice24_exit.sh 內嵌的報告後處理 Python 實跑，回傳後處理完的 slice24.md。"""
    script = (ROOT / "scripts/rust/slice24_exit.sh").read_text(encoding="utf-8")
    marker = "python3 - \"$JSON_REPORT\" \"$MD_REPORT\" \"$DRIVER_TSV\" \"$OWNER_TSV\" \"$RUN_DIR\" <<'PY'\n"
    start = script.index(marker) + len(marker)
    code = script[start:script.index("\nPY\n", start)]
    run_dir = tmp_path / "run"
    run_dir.mkdir(parents=True)
    (run_dir / "slice24.json").write_text(json.dumps({"case_verdicts": {}, "covered": [], "missing": {}, "failed": []}),
                                          encoding="utf-8")
    (run_dir / "slice24.md").write_text("# Slice 2.4 gate\n", encoding="utf-8")
    (run_dir / "driver.tsv").write_text(f"contracts-check\t0\nslice-breaker\t{breaker_exit}\ncontract-coverage\t0\n",
                                        encoding="utf-8")
    (run_dir / "owner.tsv").write_text("longrun\tBLOCKED-OWNER\n", encoding="utf-8")
    if breaker is not None:
        (run_dir / "breaker.json").write_text(json.dumps(breaker, sort_keys=True) + "\n", encoding="utf-8")
    # -I 會忽略 PYTHONUTF8；後處理會印出中文，Windows hosted runner（cp1252）須明確 -X utf8
    done = subprocess.run(
        [sys.executable, "-I", "-X", "utf8", "-c", code, str(run_dir / "slice24.json"), str(run_dir / "slice24.md"),
         str(run_dir / "driver.tsv"), str(run_dir / "owner.tsv"), str(run_dir)],
        cwd=ROOT, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=60)
    assert done.returncode == 0, done.stderr
    return (run_dir / "slice24.md").read_text(encoding="utf-8")


@pytest.mark.process_rpc
def test_slice24_report_lists_actual_breaker_state_not_just_pass(tmp_path: pathlib.Path) -> None:
    """slice24.md 必須列實際斷路器狀態；driver 列在無豁免的 INSUFFICIENT 時為 FAIL，不得只寫 PASS。"""
    breaker = _load("slice_breaker_s24_report", "scripts/rust/slice_breaker.py")
    _, _, freeze, snapshots = _synthetic_s24_freeze(tmp_path / "fixture")
    state = breaker.gate_assessment(freeze, snapshots, today="2026-12-09", stage2_estimate_weeks=0.0)
    assert state["actual_verdict"] == "INSUFFICIENT" and state["gate_verdict"] == "INSUFFICIENT"

    # 合成資料、無豁免（exit 3）：driver 列 FAIL，報告列實際狀態、快照數／分母、判定原因、豁免：無
    markdown = _run_slice24_report_postprocessor(tmp_path / "plain", breaker=state, breaker_exit="3")
    row = next(line for line in markdown.splitlines() if line.startswith("| `slice-breaker`"))
    assert "**FAIL**" in row, row
    assert "## 承接率斷路器" in markdown
    assert "實際狀態（actual_verdict）：**INSUFFICIENT**" in markdown, markdown
    assert "gate 判定（gate_verdict）：**INSUFFICIENT**" in markdown
    assert f"快照數／凍結分母: `{state['snapshot_count']}`／`{state['denominator']}`" in markdown
    assert "實際判定原因:" in markdown and "豁免：無" in markdown
    breaker_json = tmp_path / "plain" / "run" / "breaker.json"
    assert f"breaker.json sha256: `{hashlib.sha256(breaker_json.read_bytes()).hexdigest()}`" in markdown
    assert "slice-breaker exit `3`" in markdown

    # 合成的 OD-87_EXEMPT 輸入（裁決下達後才會出現；欄位值為測試夾具、非真實裁決）：driver 列須註明實際狀態而非 PASS
    exempt = dict(state, gate_verdict="OD-87_EXEMPT",
                  exemption={"decision": "TEST-FIXTURE", "date": "2000-01-01", "slice": "2.4",
                             "scope": "breaker_blocking_effect", "reason": "測試夾具"})
    markdown = _run_slice24_report_postprocessor(tmp_path / "exempt", breaker=exempt, breaker_exit="0")
    row = next(line for line in markdown.splitlines() if line.startswith("| `slice-breaker`"))
    assert "PASS" not in row and "豁免" in row and "INSUFFICIENT" in row, row
    assert "`TEST-FIXTURE`（2000-01-01）" in markdown
    assert "實際狀態（actual_verdict）：**INSUFFICIENT**" in markdown

    # 缺 breaker.json（例如 evaluate-gate exit 2）：不得顯示 PASS，並明示缺漏
    markdown = _run_slice24_report_postprocessor(tmp_path / "missing", breaker=None, breaker_exit="2")
    row = next(line for line in markdown.splitlines() if line.startswith("| `slice-breaker`"))
    assert "**FAIL**" in row and "評估輸出缺漏" in markdown, markdown


# 2.4 的擁有者豁免裁決（與 scripts/rust/slice_breaker.py 的 _EXEMPTION_RULES["2.4"] 一致）
S24_EXEMPTION_DECISION = "OD-116"
S24_EXEMPTION_DATE = "2026-12-09"


@pytest.mark.memory_only
def test_real_s24_freeze_has_owner_exemption_and_keeps_actual_state() -> None:
    """真實 2.4 凍結檔：有擁有者豁免時 gate_verdict 為豁免，同時保留實際 INSUFFICIENT、快照數與判定原因。"""
    freeze_module = _load("freeze_for_s24_real_exempt", "scripts/rust/freeze_slice_cases.py")
    breaker = _load("slice_breaker_s24_real_exempt", "scripts/rust/slice_breaker.py")
    freeze_path = ROOT / "tests/acceptance/breaker/slice_2.4.json"
    freeze = freeze_module.load_effective_freeze(freeze_path)
    snapshots = [
        json.loads(line)
        for line in freeze_path.with_name("slice_2.4.snapshots.ndjson").read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    exemption = breaker.owner_breaker_exemption(freeze)
    assert exemption is not None and exemption["decision"] == S24_EXEMPTION_DECISION, exemption
    assert exemption["date"] == S24_EXEMPTION_DATE and exemption["slice"] == "2.4", exemption
    for today in (S24_EXEMPTION_DATE, "2026-12-31"):
        state = breaker.gate_assessment(freeze, snapshots, today=today, stage2_estimate_weeks=0.0)
        assert state["actual_verdict"] == "INSUFFICIENT", state
        assert state["gate_verdict"] == "OD-87_EXEMPT", state
        assert state["exemption"]["decision"] == S24_EXEMPTION_DECISION, state
        assert state["assessment"]["insufficient_evidence"] is True and state["assessment"]["reason"], state
        assert state["snapshot_count"] == len(snapshots) and state["denominator"] == freeze["denominator"], state


@pytest.mark.memory_only
def test_s24_exemption_cli_exits_zero_and_breaker_json_keeps_actual_state(tmp_path: pathlib.Path) -> None:
    """slice24_exit.sh 走的 evaluate-gate：有豁免時 exit 0，breaker.json 仍寫實際 INSUFFICIENT 與豁免出處。"""
    breaker = _load("slice_breaker_s24_cli_exempt", "scripts/rust/slice_breaker.py")
    out = tmp_path / "breaker.json"
    rc = breaker.main(["evaluate-gate",
                       "--freeze", str(ROOT / "tests/acceptance/breaker/slice_2.4.json"),
                       "--snapshots", str(ROOT / "tests/acceptance/breaker/slice_2.4.snapshots.ndjson"),
                       "--today", S24_EXEMPTION_DATE, "--out", str(out)])
    assert rc == 0
    state = json.loads(out.read_text(encoding="utf-8"))
    assert state["actual_verdict"] == "INSUFFICIENT" and state["gate_verdict"] == "OD-87_EXEMPT", state
    assert state["exemption"]["decision"] == S24_EXEMPTION_DECISION, state


@pytest.mark.memory_only
def test_s24_exemption_rule_table_is_enforced_on_synthetic_freeze() -> None:
    """合成夾具驗證規則表：裁決編號／日期不符即拒絕、od02 不被豁免、2.1～2.3 不接受 2.4 的裁決。"""
    breaker = _load("slice_breaker_s24_rules", "scripts/rust/slice_breaker.py")

    def freeze(slice_id: str, **overrides: str) -> dict:
        exemption = {"decision": S24_EXEMPTION_DECISION, "date": S24_EXEMPTION_DATE, "slice": slice_id,
                      "scope": "breaker_blocking_effect", "reason": "合成夾具"}
        exemption.update(overrides)
        return {
            "schema_version": 1, "slice": slice_id, "denominator": 4,
            "required_case_ids": ["case-a", "case-b", "case-c", "case-d"],
            "window": {"start": "2026-11-08", "weeks": 3}, "stage2_started_at": "2026-10-21",
            "amendments": [{"amendment": 1, "breaker_exemption": exemption}],
        }

    snapshots = [{"date": "2026-11-14", "denominator": 4, "passed": 1, "rate": 0.25}]
    state = breaker.gate_assessment(freeze("2.4"), snapshots, today="2026-12-09", stage2_estimate_weeks=0.0)
    assert state["actual_verdict"] == "INSUFFICIENT" and state["gate_verdict"] == "OD-87_EXEMPT", state
    # 裁決編號、日期、scope 任一不符 → 拒絕（不得被當作有效豁免）
    for bad in ({"decision": "OD-87"}, {"date": "2026-11-14"}, {"scope": "other"}, {"reason": " "}):
        with pytest.raises(ValueError):
            breaker.gate_assessment(freeze("2.4", **bad), snapshots, today="2026-12-09", stage2_estimate_weeks=0.0)
    # od02（Stage 2 耗時＋預估超限）不被豁免
    over = breaker.gate_assessment(freeze("2.4"), snapshots, today="2026-12-09", stage2_estimate_weeks=30.0)
    assert over["actual_verdict"] == "FAIL" and over["gate_verdict"] == "FAIL", over
    # 2.1～2.3 仍只認 OD-87，不接受 2.4 的裁決；規則表以外的切片一律拒絕
    for slice_id in ("2.1", "2.2", "2.3", "2.5"):
        with pytest.raises(ValueError):
            breaker.gate_assessment(freeze(slice_id), snapshots, today="2026-12-09", stage2_estimate_weeks=0.0)
    ok = breaker.gate_assessment(freeze("2.3", decision="OD-87", date="2026-11-14"), snapshots,
                                 today="2026-12-09", stage2_estimate_weeks=0.0)
    assert ok["gate_verdict"] == "OD-87_EXEMPT" and ok["exemption"]["decision"] == "OD-87", ok
