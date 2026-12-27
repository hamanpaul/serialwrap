#!/usr/bin/env bash
# 以 WSL interop 在 Windows 本機磁碟執行 Windows GNU 測試程式。
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"

usage() {
  echo "用法：scripts/rust/win-runner.sh <exe> [args…]" >&2
}

# WSL interop 偶發暫時性無法啟動 cmd.exe（hv_sock 配置失敗）；以下兩個唯讀探測無副作用，可有界重試。
# 最多 4 次，次間睡 2、5、10 s（SW_WIN_PROBE_DELAYS 可覆寫，僅供測試）；全失敗時保留最後一次的 stderr 與 rc
# 印到 stderr，之後的失敗訊息與結束碼維持不變（fail-closed）。不得用於測試執行檔的啟動或任何有副作用的呼叫。
# probe_retry <label> <validator> <cmd…>：<validator> 為 `rc`（結束碼 0）或 `localappdata`（stdout 末行非空且非字面量）。
# 成功時結果在 PROBE_OUT（已去 \r、取末行）；失敗時回傳 1，PROBE_RC／PROBE_ERR 為最後一次嘗試的狀態。
PROBE_OUT=""
PROBE_RC=0
PROBE_ERR=""
probe_retry() {
  local label="$1" validator="$2"
  shift 2
  local -a delays
  read -r -a delays <<<"${SW_WIN_PROBE_DELAYS:-2 5 10}"
  local attempt=1 max=$((${#delays[@]} + 1)) errf out
  while :; do
    errf="$(mktemp)" || return 1
    out="$("$@" 2>"$errf")"
    PROBE_RC=$?
    PROBE_ERR="$(cat -- "$errf" 2>/dev/null)"
    rm -f -- "$errf"
    PROBE_OUT="$(printf '%s\n' "$out" | tr -d '\r' | tail -n 1)"
    case "$validator" in
      rc)
        [[ "$PROBE_RC" == "0" ]] && return 0
        ;;
      localappdata)
        # 與重試前一致：只看輸出末行（原 pipeline 的 rc 是 tail 的），有值且非字面量即採用。
        [[ -n "$PROBE_OUT" && "$PROBE_OUT" != '%LOCALAPPDATA%' ]] && return 0
        ;;
    esac
    if (( attempt >= max )); then
      printf '%s: %s 探測 %d 次皆失敗；最後一次 rc=%s stderr=%s\n' \
        "win-runner.sh" "$label" "$attempt" "$PROBE_RC" "${PROBE_ERR:-<空>}" >&2
      return 1
    fi
    sleep "${delays[$((attempt - 1))]}"
    attempt=$((attempt + 1))
  done
}

if [[ $# -lt 1 ]]; then
  usage
  exit 2
fi
if ! command -v cmd.exe >/dev/null 2>&1 || ! command -v wslpath >/dev/null 2>&1; then
  echo "win-runner.sh: 需要可執行的 WSL interop（cmd.exe、wslpath）" >&2
  exit 2
fi
if ! probe_retry "cmd.exe preflight" rc cmd.exe /c exit 0; then
  echo "win-runner.sh: cmd.exe 存在但 WSL interop 無法啟動它；證據不足" >&2
  exit 2
fi

exe_source="$1"
shift
exe_name="$(basename "$exe_source")"
list_only=0
for arg in "$@"; do
  if [[ "$arg" == "--list" ]]; then
    list_only=1
    break
  fi
done
if [[ ! -f "$exe_source" ]]; then
  echo "win-runner.sh: Windows executable 不存在：$exe_source" >&2
  exit 2
fi

local_appdata=""
if probe_retry "LOCALAPPDATA" localappdata cmd.exe /c echo %LOCALAPPDATA%; then
  local_appdata="$PROBE_OUT"
fi
if [[ -z "$local_appdata" || "$local_appdata" == '%LOCALAPPDATA%' ]]; then
  echo "win-runner.sh: 無法讀取 Windows LOCALAPPDATA" >&2
  exit 2
fi
local_appdata_unix="$(wslpath -u "$local_appdata" 2>/dev/null)" || {
  echo "win-runner.sh: 無法轉換 LOCALAPPDATA 路徑：$local_appdata" >&2
  exit 2
}

run_id="$(date +%y%m%d-%H%M%S)-$$"
staging="$local_appdata_unix/Temp/sw-rust-test/$run_id"
mkdir -p "$staging/tmp" "$staging/data"
if [[ "$list_only" == "0" ]]; then
  # drvfs 以 `case=dir` 掛載時，WSL 建立的目錄會被設為「逐目錄區分大小寫」，其下由 Windows
  # 程式新建的子目錄也會繼承；測試在 TMP 下建立的檔案因而失去 Windows 原生的不分大小寫語意
  # （例如 PATHEXT 的 `.EXE` 查不到 `.exe`）。staging/tmp 仍為空時即關閉該屬性，失敗則中止
  # （不得在非原生語意下產生 Windows 證據）。
  if ! fsutil.exe file setCaseSensitiveInfo "$(wslpath -w "$staging/tmp")" disable >/dev/null 2>&1; then
    echo "win-runner.sh: 無法關閉 staging TMP 的逐目錄大小寫區分（fsutil setCaseSensitiveInfo）；證據不足" >&2
    rm -rf -- "$staging"
    exit 2
  fi
fi
keep_staging="${SW_WIN_KEEP:-0}"
print_staging="${SW_WIN_PRINT_STAGING:-0}"
# passwd 對照夾具不得位於 USERPROFILE 下；只有其普通檔案使用 worktree 路徑。
# HOME、state 與其他 Windows 夾具仍使用原生磁碟 TMP，保留鎖與 symlink 的原生語意。
passwd_fixture_dir="$ROOT/target/win-passwd-fixtures/$run_id"
mkdir -p "$passwd_fixture_dir"
cleanup() {
  local rc=$?
  trap - EXIT
  if [[ "$keep_staging" != "1" ]]; then
    rm -rf -- "$staging"
    rm -rf -- "$passwd_fixture_dir"
  fi
  if [[ "$print_staging" == "1" ]]; then
    printf '%s\n' "$staging" >&2
  fi
  exit "$rc"
}
trap cleanup EXIT
cp -- "$exe_source" "$staging/$exe_name"
chmod +x "$staging/$exe_name"

# share_connect 需要同一次建置的 CLI 與 helper。建置留在 WSL 端，Windows 只執行配對產物。
# 外層 Cargo 仍可能持有 target 鎖，因此使用獨立 target；不由測試內推算 triple/profile 路徑。
# 測試只在收到 SW_TEST_SHARE_PAIR_DIR 時採用 staging 配對；外層殘留值不得流入其他測試執行檔。
unset SW_TEST_SHARE_PAIR_DIR
if [[ "$list_only" == "0" && "$exe_name" == share_connect-* ]]; then
  share_target="${CARGO_TARGET_DIR:-$ROOT/target}/share-e2e-windows"
  if ! (cd "$ROOT" && cargo build --locked -p sw-cli -p sw-share --bins \
      --target x86_64-pc-windows-gnu --target-dir "$share_target" --message-format=json \
      > "$staging/share-build.json"); then
    echo "win-runner.sh: 分享測試配對入口建置失敗" >&2
    exit 2
  fi
  if ! python3 - "$staging/share-build.json" "$staging" <<'PYPAIR'
import json
import shutil
import sys
from pathlib import Path

artifacts = {}
for line in Path(sys.argv[1]).read_text(encoding="utf-8").splitlines():
    item = json.loads(line)
    target = item.get("target", {})
    if item.get("reason") == "compiler-artifact" and "bin" in target.get("kind", []) and item.get("executable"):
        artifacts[target["name"]] = Path(item["executable"])
for name in ("serialwrap", "serialwrap-share-client"):
    source = artifacts.get(name)
    if source is None or not source.is_file():
        sys.exit(f"win-runner.sh: Cargo 未提供分享測試配對入口：{name}")
    shutil.copy2(source, Path(sys.argv[2]) / (name + ".exe"))
PYPAIR
  then
    exit 2
  fi
  rm -f -- "$staging/share-build.json"
  export SW_TEST_SHARE_PAIR_DIR="$staging"
fi

copy_data() {
  local rel="$1"
  local source="$ROOT/$rel"
  if [[ ! -e "$source" ]]; then
    echo "win-runner.sh: 缺少 Windows 測試資料：$rel" >&2
    rm -rf -- "$staging"
    exit 2
  fi
  mkdir -p "$staging/data/$(dirname "$rel")"
  cp -R -- "$source" "$staging/data/$rel"
}

if [[ "$list_only" == "0" ]]; then
  for rel in \
    contracts/golden \
    contracts/cli_help \
    contracts/error_codes.yaml \
    contracts/session_last_errors.yaml \
    contracts/wal_meta_events.schema.json \
    contracts/cli_schema.json \
    contracts/rpc_schema.json \
    contracts/release_manifest.schema.json \
    contracts/state_file.schema.json \
    tests/acceptance/slice21_scope.yaml \
    tests/contract_blackbox/data \
    crates/sw-cli/tests/golden \
    crates/sw-cli/src \
    sw_core/constants.py \
    sw_core/assets/skill \
    sw_core/assets/profiles \
    sw_core/assets/tools \
    VERSION; do
    copy_data "$rel"
  done
fi

# v053 體積測試在執行期讀取的資料，只搬給需要的測試執行檔（避免每支都複製數十 MB 到 Windows 磁碟）：
# - regex_no_unicode_classes 掃描資料根下全部 crates/**/*.rs（略過 target 與點開頭的目錄，與該測試的走訪相同）；
# - sw-proto lib 測試（pyre::unicode_name_tests）讀 unicode_names.tsv（不得內嵌於測試執行檔）。
# 測試本身在缺檔或掃描結果過少時失敗；改名後只會轉紅，不會默默通過。
copy_rust_sources() {
  if ! (cd "$ROOT" && find crates -type d \( -name target -o -name '.*' \) -prune -o -type f -name '*.rs' -print0 \
      | xargs -0 -r cp --parents -t "$staging/data" --); then
    echo "win-runner.sh: Windows 測試資料 staging 失敗：crates/**/*.rs" >&2
    rm -rf -- "$staging"
    exit 2
  fi
}
if [[ "$list_only" == "0" && "$exe_name" == regex_no_unicode_classes-* ]]; then
  copy_rust_sources
fi
if [[ "$list_only" == "0" && "$exe_name" == sw_proto-* ]]; then
  copy_data crates/sw-proto/src/pyre/unicode_names.tsv
fi

extra_files_raw="${SW_WIN_EXTRA_FILES:-}"
if [[ "$list_only" == "0" && "$exe_name" == lock-* && -n "${SW_WIN_SIGNAL_FILES:-}" ]]; then
  # signal_wait_harness 只供 sw-pal lock 測試的獨立子行程使用，避免複製到每個 Windows target。
  extra_files_raw="${extra_files_raw:+$extra_files_raw:}$SW_WIN_SIGNAL_FILES"
fi
if [[ "$list_only" == "0" && "$exe_name" == handoff_stop-* && -n "${SW_WIN_HANDOFF_FILES:-}" ]]; then
  extra_files_raw="${extra_files_raw:+$extra_files_raw:}$SW_WIN_HANDOFF_FILES"
fi
if [[ "$list_only" == "0" && "$exe_name" == windows_lifecycle-* && -n "${SW_WIN_LIFECYCLE_FILES:-}" ]]; then
  # 正式關窗案例需要同一提交的 CLI 與 daemon；不依賴 handoff_stop 的專屬 bundle。
  extra_files_raw="${extra_files_raw:+$extra_files_raw:}$SW_WIN_LIFECYCLE_FILES"
fi
if [[ "$list_only" == "0" && -n "$extra_files_raw" ]]; then
  IFS=: read -r -a extra_files <<< "$extra_files_raw"
  for source in "${extra_files[@]}"; do
    [[ -n "$source" ]] || continue
    if [[ ! -e "$source" ]]; then
      echo "win-runner.sh: SW_WIN_EXTRA_FILES 項目不存在：$source" >&2
      rm -rf -- "$staging"
      exit 2
    fi
    if ! cp -RL -- "$source" "$staging/"; then
      echo "win-runner.sh: Windows 測試資料 staging 失敗：$source" >&2
      rm -rf -- "$staging"
      exit 2
    fi
  done
fi

if [[ -f "$staging/serialwrapd.exe" ]]; then
  SW_TEST_SERIALWRAPD="$(wslpath -w "$staging/serialwrapd.exe")"
  export SW_TEST_SERIALWRAPD
fi
if [[ -f "$staging/serialwrap.exe" ]]; then
  SW_TEST_SERIALWRAP="$(wslpath -w "$staging/serialwrap.exe")"
  export SW_TEST_SERIALWRAP
fi

export SW_TEST_DATA_DIR="$staging/data"
export SW_TEST_PASSWD_FIXTURE_DIR="$passwd_fixture_dir"
export TMP="$staging/tmp"
export TEMP="$staging/tmp"

# WSLENV 不支援萬用字元；逐一轉送目前 shell 中的 SERIALWRAP_* 變數。
# 一般變數不加方向旗標（雙向轉送）：擁有者 host 的 WSL 2.6.1 實測 `NAME/u` 不會轉送到
# WSL→Win32 啟動的行程（`NAME`／`NAME/w` 會），與文件語意相反；不帶旗標在任何版本都會轉送。
wsl_env="${WSLENV:-}"
append_wsl_env() {
  local entry="$1" name="${1%%/*}" existing
  IFS=: read -r -a wsl_entries <<< "$wsl_env"
  for existing in "${wsl_entries[@]}"; do
    [[ "${existing%%/*}" == "$name" ]] && return 0
  done
  if [[ -n "$wsl_env" ]]; then
    wsl_env+="::$entry"
  else
    wsl_env="$entry"
  fi
  wsl_env="${wsl_env//::/:}"
}

# 配對路徑的轉送完全由本次執行決定：先移除繼承的同名項目（任何旗標、任意重複），其他項目原樣保留。
# 否則 append_wsl_env 見到同名即略過，Windows 端會收到未經 `/p` 轉換的 WSL 路徑。
# 迴圈變數限定在函式內，不得改寫呼叫者匯出的同名環境變數。
drop_inherited_share_pair() {
  local entry kept=""
  local -a entries
  IFS=: read -r -a entries <<< "$wsl_env"
  for entry in "${entries[@]}"; do
    [[ -z "$entry" || "${entry%%/*}" == SW_TEST_SHARE_PAIR_DIR ]] && continue
    kept="${kept:+$kept:}$entry"
  done
  wsl_env="$kept"
}
drop_inherited_share_pair

# SW_TEST_PYTHON：Windows 端 JSON Schema 驗證器使用的 Python 直譯器（需含 jsonschema；Windows 的 `python3`
# 常是 Store 別名樁）。只轉送、不預設；WSL 路徑先轉成 Windows 路徑，Windows 路徑原樣轉送。
if [[ -n "${SW_TEST_PYTHON:-}" && "$SW_TEST_PYTHON" == /* ]]; then
  if ! SW_TEST_PYTHON="$(wslpath -w "$SW_TEST_PYTHON" 2>/dev/null)"; then
    echo "win-runner.sh: 無法轉換 SW_TEST_PYTHON 路徑" >&2
    exit 2
  fi
  export SW_TEST_PYTHON
fi

# SW_TEST_ALLOW_SCHTASKS：P8 Task 13 擁有者授權旗標（建立暫時排程工作 sw-p8-test-<pid>），只轉送、不預設。
for name in SW_TEST_CAPS SW_TEST_USB_COM SW_TEST_USB_VID_PID SW_TEST_COM_PAIR SW_TEST_CONSOLE_PAIR SW_TEST_SEED SW_TEST_SERIALWRAPD SW_TEST_SERIALWRAP SW_TEST_ALLOW_SCHTASKS SW_TEST_PYTHON RUST_BACKTRACE RUST_TEST_THREADS; do
  [[ -v "$name" ]] && append_wsl_env "${name}"
done
while IFS= read -r name; do
  [[ "$name" == SERIALWRAP_* ]] && append_wsl_env "${name}"
done < <(compgen -e)
append_wsl_env "SW_TEST_DATA_DIR/p"
append_wsl_env "SW_TEST_PASSWD_FIXTURE_DIR/p"
[[ -v SW_TEST_SHARE_PAIR_DIR ]] && append_wsl_env "SW_TEST_SHARE_PAIR_DIR/p"
append_wsl_env "TMP/p"
append_wsl_env "TEMP/p"
export WSLENV="$wsl_env"

cd "$staging"
set +e
timeout "${SW_WIN_TIMEOUT:-900}" "./$exe_name" "$@"
exit_code=$?
set -e
exit "$exit_code"
