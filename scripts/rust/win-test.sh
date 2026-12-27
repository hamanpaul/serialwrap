#!/usr/bin/env bash
# 交叉建置並經 WSL interop 執行 Windows GNU Cargo 測試。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
RUNNER="$ROOT/scripts/rust/win-runner.sh"
COLLECTOR="$ROOT/scripts/rust/cargo_l1_results.py"
CAPS=()
PACKAGES=()
CARGO_ARGS=()
L1_SET="s1a_cargo"
DRY_RUN=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --caps)
      [[ $# -ge 2 ]] || { echo "win-test.sh: --caps 缺少值" >&2; exit 2; }
      IFS=, read -r -a parsed_caps <<< "$2"
      CAPS+=("${parsed_caps[@]}")
      shift 2
      ;;
    --package)
      [[ $# -ge 2 ]] || { echo "win-test.sh: --package 缺少值" >&2; exit 2; }
      PACKAGES+=(--package "$2")
      shift 2
      ;;
    --l1-set)
      [[ $# -ge 2 ]] || { echo "win-test.sh: --l1-set 缺少值" >&2; exit 2; }
      case "$2" in
        s1a_cargo|s1b_cargo) L1_SET="$2" ;;
        *) echo "win-test.sh: 不支援的 L1 cargo 集合 $2" >&2; exit 2 ;;
      esac
      shift 2
      ;;
    --dry-run) DRY_RUN=1; shift ;;
    --)
      shift
      CARGO_ARGS=("$@")
      break
      ;;
    *) echo "win-test.sh: 未知參數 $1" >&2; exit 2 ;;
  esac
done

is_wsl=0
if [[ -n "${WSL_DISTRO_NAME:-}" || -e /proc/sys/fs/binfmt_misc/WSLInterop ]]; then
  is_wsl=1
elif command -v wslpath >/dev/null 2>&1 && command -v cmd.exe >/dev/null 2>&1 && [[ -e /mnt/c/Windows/System32/cmd.exe ]]; then
  # 某些受控 WSL 環境會隱藏 binfmt_misc，但仍提供 Windows 掛載與 interop 工具。
  is_wsl=1
fi

if [[ "$is_wsl" == "1" ]]; then
  export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER="$RUNNER"
  export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="x86_64-w64-mingw32-gcc"
else
  unset CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER || true
fi

if [[ "$DRY_RUN" == "1" ]]; then
  printf 'L1 set: %s\n' "$L1_SET"
  if [[ "$is_wsl" == "1" ]]; then
    printf 'CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=%s\n' "$CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER"
    printf 'CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=%s\n' "$CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER"
  else
    echo "Windows native host：不注入 Cargo runner/linker。"
  fi
  printf 'cargo test --no-run --message-format=json --target x86_64-pc-windows-gnu'
  dry_run_args=("${PACKAGES[@]}" "${CARGO_ARGS[@]}")
  if ((${#dry_run_args[@]} > 0)); then
    printf ' %q' "${dry_run_args[@]}"
  fi
  printf '\n'
  exit 0
fi

if [[ "$is_wsl" == "1" && " ${PACKAGES[*]} " == *" sw-daemon "* ]]; then
  target_dir="${CARGO_TARGET_DIR:-$ROOT/target}"
  daemon_exe="$target_dir/x86_64-pc-windows-gnu/debug/serialwrapd.exe"
  # issue 269：從同一 checkout 明確建置正式入口；獨立 target 避免後續 test-fakes 建置覆蓋。
  formal_target="$target_dir/issue269-formal"
  (cd "$ROOT" && CARGO_TARGET_DIR="$formal_target" cargo build --locked \
    --package sw-cli --package sw-daemon --no-default-features --bin serialwrap --bin serialwrapd \
    --target x86_64-pc-windows-gnu)
  formal_bin="$formal_target/x86_64-pc-windows-gnu/debug"
  export SW_WIN_LIFECYCLE_FILES="$formal_bin/serialwrap.exe:$formal_bin/serialwrapd.exe"
  if [[ -n "${SW_WIN_EXTRA_FILES:-}" ]]; then
    export SW_WIN_EXTRA_FILES="$SW_WIN_EXTRA_FILES:$daemon_exe"
  else
    export SW_WIN_EXTRA_FILES="$daemon_exe"
  fi

  # handoff_stop 需由獨立 Windows CLI 子行程驗證正式設定範圍；把兩種 CLI 與 mkbundle 產物
  # 交給 win-runner 只 staging 到 handoff_stop 測試執行檔，避免每個 daemon target 重複複製 bundle。
  target_dir="${CARGO_TARGET_DIR:-$ROOT/target}"
  (cd "$ROOT" && CARGO_TARGET_DIR="$target_dir" cargo build \
    --package sw-cli --features test-fakes --bin serialwrap \
    --target x86_64-pc-windows-gnu)
  feature_cli="$target_dir/x86_64-pc-windows-gnu/debug/serialwrap.exe"
  no_fakes_target="$ROOT/target/s2-par/gpz/i22/win-no-fakes-target"
  (cd "$ROOT" && CARGO_TARGET_DIR="$no_fakes_target" cargo build \
    --package sw-cli --no-default-features --bin serialwrap \
    --target x86_64-pc-windows-gnu)
  no_fakes_cli="$no_fakes_target/x86_64-pc-windows-gnu/debug/serialwrap.exe"
  no_fakes_staged="$ROOT/target/s2-par/gpz/i22/serialwrap-no-fakes.exe"
  mkdir -p "$(dirname "$no_fakes_staged")"
  cp -- "$no_fakes_cli" "$no_fakes_staged"
  bundle="$ROOT/target/s2-par/gpz/prereqs/bundle"
  base_bundle="$ROOT/target/s2-par/gpz/prereqs/base-bundle"
  for source in "$feature_cli" "$no_fakes_staged" "$bundle" "$base_bundle"; do
    if [[ ! -e "$source" ]]; then
      echo "win-test.sh: handoff_stop staging 項目不存在：$source" >&2
      exit 2
    fi
  done
  export SW_WIN_HANDOFF_FILES="$feature_cli:$no_fakes_staged:$bundle:$base_bundle"
fi

if [[ "$is_wsl" == "1" && " ${PACKAGES[*]} " == *" sw-pal "* ]]; then
  needs_test_fakes=0
  for arg in "${CARGO_ARGS[@]}"; do
    if [[ "$arg" == *test-fakes* ]]; then
      needs_test_fakes=1
      break
    fi
  done
  if [[ "$needs_test_fakes" == "1" ]]; then
    signal_harness="$ROOT/target/x86_64-pc-windows-gnu/debug/signal_wait_harness.exe"
    if [[ -n "${SW_WIN_SIGNAL_FILES:-}" ]]; then
      export SW_WIN_SIGNAL_FILES="$SW_WIN_SIGNAL_FILES:$signal_harness"
    else
      export SW_WIN_SIGNAL_FILES="$signal_harness"
    fi
  fi
fi

collector_args=(--platform windows)
if [[ "$is_wsl" == "1" ]]; then
  collector_args+=(--runner "$RUNNER")
fi
for cap in "${CAPS[@]}"; do
  [[ -n "$cap" ]] && collector_args+=(--caps "$cap")
done
collector_args+=("${PACKAGES[@]}")
collector_args+=("${CARGO_ARGS[@]}")

cd "$ROOT"
python3 "$ROOT/scripts/rust/check_cfg_boundary.py"

run_id="$(date +%y%m%d-%H%M%S)-$$"
report_dir="$ROOT/target/win-test-report"
mkdir -p "$report_dir"
l1_name="l1-results-$run_id.json"
summary_name="summary-$run_id.json"
report_name="$run_id.json"
l1_path="$report_dir/$l1_name"
summary_path="$report_dir/$summary_name"
report_path="$report_dir/$report_name"

set +e
python3 "$COLLECTOR" --out "$l1_path" --summary-out "$summary_path" "${collector_args[@]}"
collector_rc=$?
set -e

python3 - "$ROOT" "$l1_path" "$summary_path" "$report_path" "$run_id" "$collector_rc" "${CAPS[*]}" "$L1_SET" <<'PY'
from __future__ import annotations

import json
import importlib.util
import sys
from pathlib import Path

root, l1_path, summary_path, report_path, run_id, collector_rc, caps_raw, l1_set = sys.argv[1:]
l1 = json.loads(Path(l1_path).read_text(encoding="utf-8")) if Path(l1_path).exists() else {}
summary = json.loads(Path(summary_path).read_text(encoding="utf-8")) if Path(summary_path).exists() else {}
exes = summary.get("exes", [])
evidence = set(summary.get("evidence_insufficient", []))
l1_verdict = "EVIDENCE-INSUFFICIENT"
l1_reasons = []
selected = {cap for cap in caps_raw.split() if cap}
for resource in ("windows_com", "interactive_desktop"):
    if resource not in selected:
        evidence.add(resource)
acceptance = Path(root) / "tests/acceptance"
judge_path = acceptance / "l1_judge.py"
lock_path = acceptance / "l1_required.lock.json"
if not judge_path.is_file():
    l1_reasons.append("l1_judge_missing")
if not lock_path.is_file():
    l1_reasons.append("l1_required_lock_missing")
if judge_path.is_file() and lock_path.is_file():
    try:
        lock = json.loads(lock_path.read_text(encoding="utf-8"))
        required = lock.get("sets", {}).get(l1_set, {}).get("windows")
        if not isinstance(required, dict) or not isinstance(required.get("nodeids"), list):
            l1_reasons.append(f"{l1_set}_windows_lock_missing")
        elif required.get("selector", {}).get("argv") != l1.get("argv"):
            l1_reasons.append("s1a_cargo_windows_selector_mismatch")
        else:
            spec = importlib.util.spec_from_file_location("l1_judge", judge_path)
            if spec is None or spec.loader is None:
                l1_reasons.append("l1_judge_load_failed")
            else:
                judge_module = importlib.util.module_from_spec(spec)
                spec.loader.exec_module(judge_module)
                judged = judge_module.judge(l1, required["nodeids"], platform="windows")
                l1_verdict = str(judged.get("verdict") or "INVALID")
                l1_reasons.extend(str(reason) for reason in judged.get("reasons", []))
                if l1_verdict != "PASS" and not l1_reasons:
                    l1_reasons.append(f"l1_{l1_verdict.lower()}")
    except Exception as exc:
        l1_reasons.append(f"l1_judge_error:{type(exc).__name__}")
# 本報告的 overall 僅表示要求的 Cargo 執行是否完整成功；指定凍結清單判定由 l1_verdict 單獨保留，出口 gate 必須同時檢查兩者。
run_ok = (collector_rc == "0" and bool(exes) and l1.get("finished") is True
          and l1.get("exit_code") == 0
          and all(item.get("failed") == 0 and item.get("exit") == 0 for item in exes))
overall = "pass" if run_ok else "fail"
report = {
    "run_id": run_id,
    "exes": exes,
    "overall": overall,
    "evidence_insufficient": sorted(evidence),
    "l1_results": Path(l1_path).name,
    "l1_set": l1_set,
    "l1_verdict": l1_verdict,
    "l1_reasons": sorted(set(l1_reasons)),
}
Path(report_path).write_text(json.dumps(report, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n", encoding="utf-8")
print(report_path)
sys.exit(0 if overall == "pass" else 1)
PY

if [[ "$collector_rc" -ne 0 ]]; then
  exit 1
fi
