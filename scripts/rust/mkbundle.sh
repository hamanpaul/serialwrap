#!/usr/bin/env bash
# 建立 Stage 1A／Stage 2／Stage 3 bundle：開發 bundle 可含測試鉤子；正式候選 bundle 不含故障注入 feature。
# Stage 1／2 自帶 Python runtime 與 PyYAML；Stage 3 為 Python daemon 已退役的形狀（沒有 py/、不建 venv）。
set -euo pipefail

usage() {
  cat <<'EOF'
用法：
  scripts/rust/mkbundle.sh --dev --out <目錄> [--stage 1|2|3] [--target <triple>] [--profile debug|release] [--version-override <版本>] [--with-com0com <signed zip>] [--with-com0com-fixture <fixture zip>] [--print-dir]
  scripts/rust/mkbundle.sh --dev --delegate-sentinel --out <目錄> [其他選項]
  scripts/rust/mkbundle.sh --release-bundle --profile release --out <目錄> [--symbols-out <目錄>] [其他選項]
  scripts/rust/mkbundle.sh (--dev|--release-bundle) --stage <1|2|3> --plan-only   # 只輸出 bundle_plan JSON，不建置

選項：
  --dev                    建立開發 bundle（含 test-fakes）
  --stage <1|2|3>          選擇 daemon 階段；預設 1（Stage 1A），Stage 2 使用 Rust daemon；
                           Stage 3 為退役形狀（manifest stage "3"、retirement 標記、daemon 只有 Rust launcher、
                           沒有 py/），不可與 --delegate-sentinel、--with-com0com、--with-com0com-fixture 併用；
                           --dev 建置另帶 manifest dev_build: true
  --plan-only              只依 bundle_plan 規則表向 stdout 輸出規劃 JSON 後結束；不呼叫 cargo，
                           也不建立或清除 --out（可搭配任何 --stage）；一般建包也先依同一張規則表檢查，
                           不合法的組合（例如退役後的非 Stage 3 正式建包）exit 2，不呼叫 cargo、不寫 --out
  --release-bundle         建立正式候選 bundle，不編入 sw-cli/test-fakes，並將 PyYAML 納入隔離 runtime
                           須使用乾淨 Git 工作樹（含未追蹤檔案），否則 exit 3；--dev 允許開發中來源。
                           正式候選的執行檔一律剝除符號（v053 S3），除錯資訊另存到 --symbols-out
  --symbols-out <目錄>     僅限 --release-bundle：剝除出的 <執行檔>.debug 與 SYMBOLS.json（GNU build-id 配對）的
                           輸出目錄，預設 <--out>-debug；不得位於 --out 之內。非空且非 mkbundle 建立者拒絕（exit 2）
  --delegate-sentinel      組成與 dev bundle 相同（扁平佈局於 --out 根目錄），僅將委派入口改為 P4 測試 sentinel
  --target <triple>        指定 Rust target；Windows 正式 bundle 請用 scripts/rust/mkbundle-windows.ps1（OD-78，hosted windows-latest 建置）
  --profile <name>         選擇 debug 或 release，預設為 debug
  --version-override <v>   以 <v> 取代 repo 的 VERSION 作為 bundle 版本；CLI 與 Rust daemon 都回報 <v>，
                           VERSION 檔不變。只供測試與配對用 bundle，正式發布不得使用
  --with-com0com <zip>     驗證上游簽章套件雜湊並抽取 x64 driver payload
  --with-com0com-fixture <zip> 僅供測試：略過上游雜湊驗證，仍檢查完整 x64 payload
  --out <目錄>             指定輸出目錄；非空且非 mkbundle 建立者拒絕（exit 2，不寫入）；mkbundle 建立者每次整個重建
  --print-dir              保留後續階段介面；成功時 stdout 一律輸出絕對目錄
  -h, --help               顯示此說明
EOF
}

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
DEV=0
RELEASE_BUNDLE=0
SENTINEL=0
PLAN_ONLY=0
STAGE=1
PROFILE=debug
TARGET=""
OUT="$REPO_ROOT/target/mkbundle-dev"
VERSION_OVERRIDE=""
COM0COM_ZIP=""
COM0COM_FIXTURE=0
SYMBOLS_OUT=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help) usage; exit 0 ;;
    --dev) DEV=1; shift ;;
    --release-bundle) RELEASE_BUNDLE=1; shift ;;
    --delegate-sentinel) SENTINEL=1; shift ;;
    --plan-only) PLAN_ONLY=1; shift ;;
    --stage)
      if [[ $# -lt 2 ]]; then
        echo "mkbundle.sh: --stage 缺少階段參數" >&2
        exit 2
      fi
      STAGE="$2"
      shift 2
      ;;
    --print-dir) shift ;;
    --out)
      if [[ $# -lt 2 ]]; then
        echo "mkbundle.sh: --out 缺少目錄參數" >&2
        exit 2
      fi
      OUT="$2"
      shift 2
      ;;
    --symbols-out)
      if [[ $# -lt 2 ]]; then
        echo "mkbundle.sh: --symbols-out 缺少目錄參數" >&2
        exit 2
      fi
      SYMBOLS_OUT="$2"
      shift 2
      ;;
    --target)
      if [[ $# -lt 2 ]]; then
        echo "mkbundle.sh: --target 缺少 target triple" >&2
        exit 2
      fi
      TARGET="$2"
      shift 2
      ;;
    --profile)
      if [[ $# -lt 2 ]]; then
        echo "mkbundle.sh: --profile 缺少 profile 名稱" >&2
        exit 2
      fi
      PROFILE="$2"
      shift 2
      ;;
    --version-override)
      if [[ $# -lt 2 ]]; then
        echo "mkbundle.sh: --version-override 缺少版本參數" >&2
        exit 2
      fi
      VERSION_OVERRIDE="$2"
      shift 2
      ;;
    --with-com0com)
      if [[ $# -lt 2 ]]; then
        echo "mkbundle.sh: --with-com0com 缺少 signed zip" >&2
        exit 2
      fi
      COM0COM_ZIP="$2"
      shift 2
      ;;
    --with-com0com-fixture)
      if [[ $# -lt 2 ]]; then
        echo "mkbundle.sh: --with-com0com-fixture 缺少 zip" >&2
        exit 2
      fi
      COM0COM_ZIP="$2"
      COM0COM_FIXTURE=1
      shift 2
      ;;
    *) echo "mkbundle.sh: 未知參數 $1" >&2; exit 2 ;;
  esac
done

if [[ "$DEV" -eq 1 && "$RELEASE_BUNDLE" -eq 1 ]]; then
  echo "mkbundle.sh: --dev 與 --release-bundle 不可並用" >&2
  exit 2
fi
if [[ "$DEV" -eq 0 && "$RELEASE_BUNDLE" -eq 0 ]]; then
  echo "mkbundle.sh: 必須指定 --dev 或 --release-bundle" >&2
  exit 2
fi
if [[ -n "$SYMBOLS_OUT" && "$RELEASE_BUNDLE" -ne 1 ]]; then
  echo "mkbundle.sh: --symbols-out 僅適用 --release-bundle（dev bundle 不剝除符號）" >&2
  exit 2
fi
if [[ "$SENTINEL" -eq 1 && "$DEV" -ne 1 ]]; then
  echo "mkbundle.sh: --delegate-sentinel 僅支援 --dev" >&2
  exit 2
fi
if [[ "$STAGE" != 1 && "$STAGE" != 2 && "$STAGE" != 3 ]]; then
  echo "mkbundle.sh: --stage 僅支援 1、2 或 3" >&2
  exit 2
fi
if [[ ( "$STAGE" == 2 || "$STAGE" == 3 ) && "$SENTINEL" -eq 1 ]]; then
  echo "mkbundle.sh: --stage $STAGE 不支援 --delegate-sentinel" >&2
  exit 2
fi
# com0com 是 Windows 選用元件；本腳本只組非 Windows 的包，Stage 3 退役形狀也不含 optional/。
# 正式 Windows 包由 mkbundle-windows.ps1 附 com0com，不經這裡。
if [[ "$STAGE" == 3 && -n "$COM0COM_ZIP" ]]; then
  echo "mkbundle.sh: --stage 3 不支援 --with-com0com／--with-com0com-fixture" >&2
  exit 2
fi
if [[ "$PROFILE" != debug && "$PROFILE" != release ]]; then
  echo "mkbundle.sh: --profile 僅支援 debug 或 release" >&2
  exit 2
fi
if [[ -n "$COM0COM_ZIP" && ! -f "$COM0COM_ZIP" ]]; then
  echo "mkbundle.sh: com0com zip 不存在：$COM0COM_ZIP" >&2
  exit 2
fi
if [[ "$SENTINEL" -eq 1 && -n "$COM0COM_ZIP" ]]; then
  echo "mkbundle.sh: com0com 需使用完整 --dev bundle，不能與 --delegate-sentinel 合併" >&2
  exit 2
fi

# bundle_plan 規則表守門。必須早於 Git 工作樹檢查、--out 所有權檢查與任何 cargo／rustc 呼叫。
# --plan-only：只輸出規則表的結果；不建置、不建立也不清除 --out，且不要求乾淨工作樹；bundle-plan 的結束碼與
# stdout／stderr 原樣傳出。
# 一般建包：同一張規則表也守門（例如退役 metadata 為 retired:true 時，「1A～2.4、非 dev」的正式建包以
# HARNESS_RETIREMENT_INCONSISTENT 拒絕）；規劃 JSON 丟棄，所以成功時 stdout 仍只有最後的絕對目錄，
# 失敗時以 bundle-plan 的結束碼退出（受控文字走 stderr），不寫 --out。
plan_args=(retirement bundle-plan --stage "$STAGE")
if [[ "$DEV" -eq 1 ]]; then
  plan_args+=(--dev)
fi
if [[ "$PLAN_ONLY" -eq 1 ]]; then
  cd "$REPO_ROOT"
  exec python3 -B -m tools.stage3 "${plan_args[@]}"
fi
(cd "$REPO_ROOT" && python3 -B -m tools.stage3 "${plan_args[@]}" > /dev/null) || exit $?

# 正式候選以提交作為來源證據；開發 bundle 保留供先紅後綠測試使用。
SOURCE_REVISION=""
require_clean_release_source() {
  [[ "$RELEASE_BUNDLE" -eq 1 ]] || return 0
  local status revision
  status="$(git -C "$REPO_ROOT" status --porcelain --untracked-files=all)" || {
    echo "mkbundle.sh: 正式候選需要可核對的 Git 工作樹" >&2; exit 3;
  }
  if [[ -n "$status" ]]; then
    echo "mkbundle.sh: 正式候選需要乾淨工作樹：請先提交來源變更（含未追蹤檔案）" >&2
    exit 3
  fi
  revision="$(git -C "$REPO_ROOT" rev-parse HEAD)"
  if [[ -n "$SOURCE_REVISION" && "$SOURCE_REVISION" != "$revision" ]]; then
    echo "mkbundle.sh: 建置期間 HEAD 已變更，無法確認來源版本" >&2; exit 3
  fi
  SOURCE_REVISION="$revision"
}
require_clean_release_source

# 輸出目錄所有權：mkbundle 建立的目錄會寫入 OWNER_MARKER。非空且無該 marker 的目錄一律拒絕，
# 且在任何寫入前即退出；否則 sentinel（頂層 release-manifest.json／py／bin）與 dev（versions/）佈局會混在同一目錄，
# 使 bundle 定位取到過期的頂層 manifest。
OWNER_MARKER=".mkbundle-owner"
refuse_foreign_out() {
  if [[ -e "$OUT" && ! -d "$OUT" ]]; then
    echo "mkbundle.sh: --out 已存在且不是目錄：$OUT" >&2
    exit 2
  fi
  if [[ -d "$OUT" && ! -f "$OUT/$OWNER_MARKER" && -n "$(ls -A -- "$OUT")" ]]; then
    echo "mkbundle.sh: 拒絕寫入非空且非 mkbundle 建立的目錄：$OUT（請改用新目錄，或先自行移除後重試）" >&2
    exit 2
  fi
}
refuse_foreign_out

# v053 體積 S3：正式候選剝除符號，除錯資訊另存到 bundle 之外的符號目錄（預設 <--out>-debug），打包成獨立發布資產。
# 符號目錄與 --out 相同的所有權規則：非空且無 owner marker 者拒絕。
refuse_foreign_symbols_out() {
  if [[ -e "$SYMBOLS_OUT" && ! -d "$SYMBOLS_OUT" ]]; then
    echo "mkbundle.sh: --symbols-out 已存在且不是目錄：$SYMBOLS_OUT" >&2
    exit 2
  fi
  if [[ -d "$SYMBOLS_OUT" && ! -f "$SYMBOLS_OUT/$OWNER_MARKER" && -n "$(ls -A -- "$SYMBOLS_OUT")" ]]; then
    echo "mkbundle.sh: 拒絕寫入非空且非 mkbundle 建立的符號目錄：$SYMBOLS_OUT（請改用新目錄，或先自行移除後重試）" >&2
    exit 2
  fi
}
OBJCOPY="${OBJCOPY:-objcopy}"
SYMBOL_STAGE=""
if [[ "$RELEASE_BUNDLE" -eq 1 ]]; then
  SYMBOLS_OUT="${SYMBOLS_OUT:-${OUT%/}-debug}"
  out_abs="$(realpath -m -- "$OUT")"
  symbols_abs="$(realpath -m -- "$SYMBOLS_OUT")"
  if [[ "$symbols_abs" == "$out_abs" || "$symbols_abs" == "$out_abs"/* || "$out_abs" == "$symbols_abs"/* ]]; then
    echo "mkbundle.sh: --symbols-out 不得與 --out 相同或互相包含（安裝包不得含符號檔）：$SYMBOLS_OUT" >&2
    exit 2
  fi
  refuse_foreign_symbols_out
  if ! command -v "$OBJCOPY" > /dev/null; then
    echo "mkbundle.sh: 正式候選需要 objcopy（binutils）剝除並另存符號：找不到 $OBJCOPY" >&2
    exit 2
  fi
fi

HOST_TRIPLE="$(rustc -vV | awk '/^host:/ {print $2}')"
if [[ -z "$TARGET" ]]; then
  TARGET="$HOST_TRIPLE"
fi
case "$TARGET" in
  *-windows-*)
    echo "mkbundle.sh: Windows bundle 由 P3-T17 承接（正式 bundle 請用 scripts/rust/mkbundle-windows.ps1，OD-78），此腳本拒絕產生不完整的 dev bundle" >&2
    exit 2
    ;;
esac

VERSION="${VERSION_OVERRIDE:-$(tr -d ' \n' < "$REPO_ROOT/VERSION")}"
if [[ ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "mkbundle.sh: bundle version 必須符合 MAJOR.MINOR.PATCH" >&2
  exit 2
fi

# v053 R3：daemon（lazy DFA＋字面前置過濾＋PikeVM）與 CLI（只留 PikeVM）一律各自呼叫 cargo；cargo 會合併同一次建置的 feature，
# 合併建置會讓 CLI 跟著帶上 lazy DFA。建完後以 check_regex_engine.py 核對兩支執行檔的引擎標記。
DAEMON_BUILD_ARGS=(build -p sw-daemon)
CLI_BUILD_ARGS=(build -p sw-cli)
# 分享連線端（issue 414）：TLS／WebSocket 只在這支執行檔，同樣獨立建置；只放進正式候選，不帶測試 feature。
SHARE_BUILD_ARGS=(build -p sw-share --bin serialwrap-share-client)
SHARE_NAME=serialwrap-share-client
SHARE_SRC=""
# 更新 race barrier 與安裝故障注入僅編入 `--dev` bundle；正式候選不帶測試 feature。
if [[ "$DEV" -eq 1 ]]; then
  DAEMON_BUILD_ARGS+=(--features test-fakes)
  CLI_BUILD_ARGS+=(--features test-fakes)
fi
if [[ -n "$COM0COM_ZIP" ]]; then
  CLI_BUILD_ARGS+=(-p sw-com0com-helper)
fi
if [[ "$PROFILE" == release ]]; then
  DAEMON_BUILD_ARGS+=(--release)
  CLI_BUILD_ARGS+=(--release)
  SHARE_BUILD_ARGS+=(--release)
fi
if [[ "$TARGET" != "$HOST_TRIPLE" ]]; then
  DAEMON_BUILD_ARGS+=(--target "$TARGET")
  CLI_BUILD_ARGS+=(--target "$TARGET")
  SHARE_BUILD_ARGS+=(--target "$TARGET")
fi
# 呼叫端可指定隔離的 Cargo target dir；相對路徑一律相對 repo root 解讀。
BUILD_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
if [[ "$BUILD_ROOT" != /* ]]; then
  BUILD_ROOT="$REPO_ROOT/$BUILD_ROOT"
fi

# v053 R8：除錯資訊（DW_AT_comp_dir、行號表）會寫入絕對路徑，不同目錄建出的位元組就不同（V053-16bb798-1）。
# 正式候選把工作樹換成 /workspace、target 目錄換成 /target，兩支執行檔的每次 cargo 呼叫都帶同一組設定。
# - 用 `--config` 設 `target.<host>.rustflags`：與 .cargo/config.toml 的 ICF／RELR 同一個鍵，來源不同的陣列會合併；
#   `build.rustflags` 的優先序低於 `target.<triple>.rustflags`，會被後者蓋掉而等於沒加。
# - 工作樹在前、target 目錄在後：target 目錄在工作樹之內時（預設的 target/），rustc 取最後符合的那條，較窄的才不被工作樹吃掉。
# - 邏輯路徑與實體路徑（符號連結解開後）都放：cargo 的工作目錄是實體路徑，呼叫端傳進來的可能是邏輯路徑；相同的只放一次。
# - 路徑含雙引號、反斜線或換行時無法安全放進 TOML 字串，直接停止，不默默略過 remap。
# 同一組路徑也交給 check_link_profile.py 當 --forbid-path，核對剝除後的執行檔與分離的 .debug 都不含它們。
REMAP_FORBID=()
if [[ "$RELEASE_BUNDLE" -eq 1 ]]; then
  remap_entries=()
  add_remap() { # <來源路徑> <代換字串>
    local from="$1" to="$2" entry
    case "$from" in
      *\"*|*\\*|*$'\n'*)
        echo "mkbundle.sh: 路徑含雙引號、反斜線或換行，無法放進 remap 設定（--remap-path-prefix）：$from" >&2
        exit 2
        ;;
    esac
    for entry in "${remap_entries[@]+"${remap_entries[@]}"}"; do
      [[ "$entry" == "$from=$to" ]] && return 0
    done
    remap_entries+=("$from=$to")
    REMAP_FORBID+=(--forbid-path "$from")
  }
  add_remap "$REPO_ROOT" /workspace
  add_remap "$(cd "$REPO_ROOT" && pwd -P)" /workspace
  add_remap "$BUILD_ROOT" /target
  add_remap "$(realpath -m -- "$BUILD_ROOT")" /target
  remap_toml=""
  for entry in "${remap_entries[@]}"; do
    remap_toml+="${remap_toml:+,}\"--remap-path-prefix=${entry}\""
  done
  DAEMON_BUILD_ARGS+=(--config "target.${TARGET}.rustflags=[${remap_toml}]")
  CLI_BUILD_ARGS+=(--config "target.${TARGET}.rustflags=[${remap_toml}]")
  SHARE_BUILD_ARGS+=(--config "target.${TARGET}.rustflags=[${remap_toml}]")
fi

# Stage 1 編譯期嵌入 Python daemon 的程式碼指紋（#241）；Stage 2／3 先建 Rust daemon，
# 再嵌入其執行檔 SHA-256 前 12 位。兩者都在 cargo 期間改寫占位檔，結束或失敗都還原。
STAMP_FILE="$REPO_ROOT/crates/sw-cli/src/embedded_code_fingerprint.bin"
STAMP_PLACEHOLDER='SWFP1:000000000000'
stamp_active=0
restore_code_fingerprint_stamp() {
  if [[ "${stamp_active:-0}" -eq 1 ]]; then
    printf '%s' "$STAMP_PLACEHOLDER" > "$STAMP_FILE"
    stamp_active=0
  fi
}
remove_symbol_stage() {
  if [[ -n "${SYMBOL_STAGE:-}" && -d "$SYMBOL_STAGE" ]]; then
    rm -rf -- "$SYMBOL_STAGE"
  fi
}
on_exit() {
  restore_code_fingerprint_stamp
  remove_symbol_stage
}
trap on_exit EXIT
if [[ "$RELEASE_BUNDLE" -eq 1 ]]; then
  SYMBOL_STAGE="$(mktemp -d)"
fi

# 剝除 $1 的符號：除錯資訊另存成 $SYMBOL_STAGE/<名稱>.debug（保留 GNU build-id 以配對），剝除後的執行檔寫到
# $SYMBOL_STAGE/<名稱> 並以 .gnu_debuglink 指回 .debug。cargo 產物原地不動。
split_release_symbols() {
  local src="$1" name
  name="$(basename -- "$src")"
  rm -f -- "$SYMBOL_STAGE/$name" "$SYMBOL_STAGE/$name.debug" "$SYMBOL_STAGE/$name.stripped"
  "$OBJCOPY" --only-keep-debug --compress-debug-sections=zlib -- "$src" "$SYMBOL_STAGE/$name.debug"
  "$OBJCOPY" --strip-all -- "$src" "$SYMBOL_STAGE/$name.stripped"
  "$OBJCOPY" --add-gnu-debuglink="$SYMBOL_STAGE/$name.debug" -- "$SYMBOL_STAGE/$name.stripped" "$SYMBOL_STAGE/$name"
  rm -f -- "$SYMBOL_STAGE/$name.stripped"
  chmod +x "$SYMBOL_STAGE/$name"
}
BUILD_DIR="$BUILD_ROOT"
if [[ "$TARGET" != "$HOST_TRIPLE" ]]; then
  BUILD_DIR+="/$TARGET"
fi
BUILD_DIR+="/$PROFILE"

if [[ "$STAGE" == 2 || "$STAGE" == 3 ]]; then
  (cd "$REPO_ROOT" && SW_BUNDLE_VERSION="$VERSION" CARGO_TARGET_DIR="$BUILD_ROOT" cargo "${DAEMON_BUILD_ARGS[@]}" --quiet)
  DAEMON_SRC="$BUILD_DIR/serialwrapd"
  if [[ ! -x "$DAEMON_SRC" ]]; then
    echo "mkbundle.sh: cargo build 後找不到 Rust daemon：$DAEMON_SRC" >&2
    exit 1
  fi
  if [[ "$RELEASE_BUNDLE" -eq 1 ]]; then
    # 指紋取剝除後、實際放進 bundle 的 daemon：剝除必須在計算指紋之前（v053 S3）。
    # 剝除前先掃 cargo 原檔（含符號表與除錯字串），測試鉤子檢查不因剝除而變弱。
    python3 "$REPO_ROOT/scripts/rust/check_test_hook_markers.py" --binary "$DAEMON_SRC" >&2
    split_release_symbols "$DAEMON_SRC"
    DAEMON_SRC="$SYMBOL_STAGE/serialwrapd"
  fi
  EARLY_FP="$(sha256sum -- "$DAEMON_SRC" | cut -c1-12)"
else
  EARLY_FP="$(python3 -I -B - "$REPO_ROOT" <<'PY'
import sys
from pathlib import Path

root = Path(sys.argv[1])
sys.path.insert(0, str(root))
from sw_core.version import compute_code_fingerprint

print(compute_code_fingerprint(str(root / "sw_core")) or "")
PY
)"
fi
if [[ -n "$EARLY_FP" ]]; then
  if [[ ! "$EARLY_FP" =~ ^[0-9a-f]{12}$ ]]; then
    echo "mkbundle.sh: 程式碼指紋格式不符：$EARLY_FP" >&2
    exit 1
  fi
  printf 'SWFP1:%s' "$EARLY_FP" > "$STAMP_FILE"
  stamp_active=1
fi
if [[ "$STAGE" == 1 ]]; then
  # Stage 2／3 的 daemon 已在計算指紋前建好；Stage 1 在這裡建，仍與 CLI 分開呼叫。
  (cd "$REPO_ROOT" && SW_BUNDLE_VERSION="$VERSION" CARGO_TARGET_DIR="$BUILD_ROOT" cargo "${DAEMON_BUILD_ARGS[@]}" --quiet)
fi
(cd "$REPO_ROOT" && SW_BUNDLE_VERSION="$VERSION" CARGO_TARGET_DIR="$BUILD_ROOT" cargo "${CLI_BUILD_ARGS[@]}" --quiet)
restore_code_fingerprint_stamp
if [[ "$RELEASE_BUNDLE" -eq 1 ]]; then
  (cd "$REPO_ROOT" && SW_BUNDLE_VERSION="$VERSION" CARGO_TARGET_DIR="$BUILD_ROOT" cargo "${SHARE_BUILD_ARGS[@]}" --quiet)
  SHARE_SRC="$BUILD_DIR/$SHARE_NAME"
  if [[ ! -x "$SHARE_SRC" ]]; then
    echo "mkbundle.sh: cargo build 後找不到分享連線端：$SHARE_SRC" >&2
    exit 1
  fi
fi
require_clean_release_source

BIN_SRC="$BUILD_DIR/serialwrap"
DAEMON_SRC="$BUILD_DIR/serialwrapd"
CLI_NAME=serialwrap
DAEMON_NAME=serialwrapd
if [[ ! -x "$BIN_SRC" && -x "$BUILD_DIR/serialwrap.exe" ]]; then
  BIN_SRC="$BUILD_DIR/serialwrap.exe"
  DAEMON_SRC="$BUILD_DIR/serialwrapd.exe"
  CLI_NAME=serialwrap.exe
  DAEMON_NAME=serialwrapd.exe
fi
if [[ ! -x "$BIN_SRC" || ! -x "$DAEMON_SRC" ]]; then
  echo "mkbundle.sh: cargo build 後仍找不到 $BIN_SRC" >&2
  exit 1
fi
# 第三方授權清單（v053 M7）：與這次連結的套件不符就停止，此時還沒動到 --out。
case "$TARGET" in
  *-windows-*) LICENSE_PLATFORM=windows ;;
  *) LICENSE_PLATFORM=linux ;;
esac
python3 -I -B "$REPO_ROOT/scripts/rust/third_party_licenses.py" check --platform "$LICENSE_PLATFORM" >&2
# regex 引擎核對（v053 R2／R3）：cargo 原檔先核對；daemon 必須是 lazy DFA＋字面前置過濾＋PikeVM、CLI 只能是 PikeVM，不符就中止（此時還沒動到 --out）。
python3 -I -B "$REPO_ROOT/scripts/rust/check_regex_engine.py" --binary "$BIN_SRC" --binary "$DAEMON_SRC" >&2
if [[ "$RELEASE_BUNDLE" -eq 1 ]]; then
  # 測試鉤子檢查先掃剝除前的 cargo 原檔（含符號表與除錯字串，與剝除前同強度），剝除後再掃實際放進 bundle 的檔案。
  python3 "$REPO_ROOT/scripts/rust/check_test_hook_markers.py" \
    --binary "$BIN_SRC" --binary "$DAEMON_SRC" >&2
  # 剝除 CLI（Stage 1 的 daemon 也在這裡剝除；Stage 2／3 的 daemon 已在計算指紋前剝除），檢查與組裝都用剝除後的檔案。
  split_release_symbols "$BIN_SRC"
  BIN_SRC="$SYMBOL_STAGE/$CLI_NAME"
  if [[ "$STAGE" == 1 ]]; then
    split_release_symbols "$DAEMON_SRC"
  fi
  DAEMON_SRC="$SYMBOL_STAGE/$DAEMON_NAME"
  python3 "$REPO_ROOT/scripts/rust/check_test_hook_markers.py" \
    --binary "$BIN_SRC" --binary "$DAEMON_SRC" >&2
  # 引擎標記與引擎程式碼在剝除符號後仍須成立：核對的是實際放進安裝包的檔案。
  python3 -I -B "$REPO_ROOT/scripts/rust/check_regex_engine.py" --binary "$BIN_SRC" --binary "$DAEMON_SRC" >&2
  # 連結設定核對（v053 R7／R8）：符號版本不高於 0.5.2、RELR 已啟用、panic 仍是 unwind、建置路徑沒有外洩；核對放進安裝包的（剝除後）檔案。
  # 除錯符號檔（<名稱>.debug，zlib 壓縮）也要核對：路徑只會留在那裡（DW_AT_comp_dir、行號表）。
  python3 -I -B "$REPO_ROOT/scripts/rust/check_link_profile.py" --platform linux \
    "${REMAP_FORBID[@]}" --binary "$BIN_SRC" --binary "$DAEMON_SRC" \
    --debug-file "$SYMBOL_STAGE/$CLI_NAME.debug" --debug-file "$SYMBOL_STAGE/$DAEMON_NAME.debug" >&2
  # 分享連線端走同一組核對：剝除前後的測試鉤子、連結設定與建置路徑。
  python3 "$REPO_ROOT/scripts/rust/check_test_hook_markers.py" --binary "$SHARE_SRC" >&2
  split_release_symbols "$SHARE_SRC"
  SHARE_SRC="$SYMBOL_STAGE/$SHARE_NAME"
  python3 "$REPO_ROOT/scripts/rust/check_test_hook_markers.py" --binary "$SHARE_SRC" >&2
  python3 -I -B "$REPO_ROOT/scripts/rust/check_link_profile.py" --platform linux \
    "${REMAP_FORBID[@]}" --binary "$SHARE_SRC" --debug-file "$SYMBOL_STAGE/$SHARE_NAME.debug" >&2
fi
if [[ -n "$EARLY_FP" ]]; then
  # 複製到沒有 manifest 的目錄再問 --version，確認指紋在執行檔裡，而不是靠旁邊的 manifest。
  verify_dir="$(mktemp -d)"
  cp "$BIN_SRC" "$verify_dir/serialwrap"
  chmod +x "$verify_dir/serialwrap"
  version_out="$(env -u SERIALWRAP_RELEASE_MANIFEST "$verify_dir/serialwrap" --version 2>"$verify_dir/err" || true)"
  verify_err="$(cat "$verify_dir/err" 2>/dev/null || true)"
  rm -rf "$verify_dir"
  case "$version_out" in
    *" (code ${EARLY_FP})"*) ;;
    *)
      echo "mkbundle.sh: 離開 manifest 的 CLI 未回報程式碼指紋 ${EARLY_FP}：${version_out}${verify_err}" >&2
      exit 1
      ;;
  esac
fi
# cargo 建置成功後才動輸出目錄（cargo 失敗時既有輸出不受影響）。再檢一次所有權，通過後清空 mkbundle 自有目錄，
# 確保每次只留下單一佈局（sentinel 或 dev），不殘留另一種佈局或過期檔案。組裝階段失敗會留下帶 owner marker 的半成品，下次執行會重建。
refuse_foreign_out
if [[ -d "$OUT" ]]; then
  OUT="$(cd "$OUT" && pwd -P)"
  find "$OUT" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +
fi
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd -P)"
printf 'mkbundle.sh 建立的輸出目錄；非空且無此檔案者會被拒絕覆寫\n' > "$OUT/$OWNER_MARKER"

sha256_file() {
  sha256sum -- "$1" | awk '{print $1}'
}

# Stage 1／2 的版本根組裝：以 bundle_python_runtime.py 組 py/（啟動檔＋PyYAML＋兩份 sw_core），並以 bundle 內的 Python
# 計算 golden、package tree、指紋與各項雜湊。變數皆為全域。
# v053 E3：py/bin/python3 是內容固定的啟動檔（scripts/rust/bundle-python3-launcher），執行主機的 /usr/bin/python3.12；
# py/ 不再建 venv，因此沒有 pip、activate、include、直譯器複本；YD3 僅允許 yaml 的 unchecked-hash 編譯檔。
compute_python_layout() {
  PY_DIR="$VERSION_DIR/py"
  # PyYAML（含 C 擴充）取自 PATH 上的 python3：必須是 Python 3.12（正式建置為 /usr/bin/python3.12 的 build venv）。
  python3 "$REPO_ROOT/scripts/rust/bundle_python_runtime.py" --py-dir "$PY_DIR" --repo "$REPO_ROOT" --version "$VERSION"
  PYTHON="$PY_DIR/bin/python3"
  PY_SITE="$("$PYTHON" -I -B -c 'import sysconfig; print(sysconfig.get_path("purelib"))')"

  PYTHON_VERSION="$("$PYTHON" -I -B -c 'import platform; print(platform.python_version())')"
  EXPECTED_PYTHON_VERSION="$(python3 - "$REPO_ROOT/contracts/cli_help/_meta.json" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    print(json.load(handle)["python_version"])
PY
)"
  if [[ "$PYTHON_VERSION" != "$EXPECTED_PYTHON_VERSION" ]]; then
    echo "mkbundle.sh: Python 版本不符，預期 $EXPECTED_PYTHON_VERSION，實際 $PYTHON_VERSION" >&2
    exit 1
  fi

  # 以 P1 的正式實作先核對 golden，再計算 bundle 內的 Python package tree。
  "$PYTHON" -I -B - "$REPO_ROOT/contracts/golden/tree_sha256.ndjson" "$VERSION_DIR" <<'PY'
import json
import pathlib
import sys
import tempfile

import sw_core.release_manifest as manifest

golden_path = pathlib.Path(sys.argv[1])
temp_root = pathlib.Path(sys.argv[2])
for number, line in enumerate(golden_path.read_text(encoding="utf-8").splitlines(), 1):
    fixture = json.loads(line)
    with tempfile.TemporaryDirectory(prefix=".tree-sha256-", dir=temp_root) as raw_root:
        root = pathlib.Path(raw_root)
        for relative, content in fixture["files"].items():
            path = root.joinpath(*relative.split("/"))
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")
        actual = manifest.tree_sha256(str(root))
        if actual != fixture["tree_sha256"]:
            raise SystemExit(f"tree_sha256 golden #{number} 不符：{actual}")
PY

  PACKAGE_TREE_SHA="$("$PYTHON" -I -B -c 'import sw_core.release_manifest as m; print(m.package_tree_sha256())')"
  CODE_FINGERPRINT="$("$PYTHON" -I -B - "$PY_DIR/sw_core" "$PY_SITE/sw_core" \
    "$VERSION_DIR/bin/$DAEMON_NAME" "$STAGE" "$EARLY_FP" <<'PY'
import hashlib
import pathlib
import sys

import sw_core.version as version

bundled_package, installed_package = (pathlib.Path(value).resolve() for value in sys.argv[1:3])
daemon_binary = pathlib.Path(sys.argv[3])
stage, build_fingerprint = sys.argv[4:6]
loaded_package = pathlib.Path(version.__file__).resolve().parent
if loaded_package != installed_package:
    raise SystemExit(f"daemon bundle runtime 載入了非預期 sw_core：{loaded_package}")
if stage == "2":
    fingerprint = hashlib.sha256(daemon_binary.read_bytes()).hexdigest()[:12]
    if fingerprint != build_fingerprint:
        raise SystemExit(f"Rust daemon 指紋與編譯期指紋不一致：{fingerprint} != {build_fingerprint}")
else:
    fingerprints = [
        version.compute_code_fingerprint(str(root))
        for root in (installed_package, bundled_package)
    ]
    if fingerprints[0] is None or fingerprints[0] != fingerprints[1]:
        raise SystemExit(f"bundle 的兩份 sw_core 指紋不一致：{fingerprints}")
    fingerprint = fingerprints[0]
print(fingerprint)
PY
  )"
  if [[ "$CODE_FINGERPRINT" != "$EARLY_FP" ]]; then
    echo "mkbundle.sh: 編譯時嵌入的指紋 ${EARLY_FP} 與 bundle sw_core 指紋 ${CODE_FINGERPRINT} 不一致" >&2
    exit 1
  fi
  PROFILE_TREE_SHA="$("$PYTHON" -I -B -c 'import sw_core.release_manifest as m, sys; print(m.tree_sha256(sys.argv[1]))' "$REPO_ROOT/sw_core/assets/profiles")"
  CLI_SHA="$(sha256_file "$VERSION_DIR/bin/$CLI_NAME")"
  LAUNCHER_SHA="$(sha256_file "$VERSION_DIR/bin/$DAEMON_NAME")"
  RUNTIME_REALPATH="$(realpath "$PYTHON")"
  RUNTIME_SHA="$(sha256_file "$RUNTIME_REALPATH")"
  SKILL_SHA="$(sha256_file "$REPO_ROOT/sw_core/assets/skill/SKILL.md")"
  SKILL_WINDOWS_SHA="$(sha256_file "$REPO_ROOT/sw_core/assets/skill/SKILL_WINDOWS.md")"
  SUPERVISOR_SHA="$(sha256_file "$REPO_ROOT/sw_core/systemd_units.py")"
}

# Stage 3（Python daemon 已退役）的版本根組裝：版本根只有 bin/serialwrap、bin/serialwrapd、資產檔、
# THIRD-PARTY-LICENSES.txt、release-manifest.json 與 SHA256SUMS；沒有 py/、不建 venv、不出貨任何 Python 檔。
# D4 (a)：出貨 assets/skill/SKILL.md、assets/skill/SKILL_WINDOWS.md、assets/profiles/**，位元組與 repo 的 sw_core/assets 相同；
# components.supervisor.definition_sha256 仍取 sw_core/systemd_units.py 的雜湊，但該檔不出貨。
# 資產與監管雜湊以主機 python3 -I -B 匯入 repo 內的 sw_core.release_manifest 計算，演算法與輸入檔和 Stage 1／2 完全相同，
# 所以 contract_revision、target、components.assets、components.supervisor 與 Stage 1 逐值相等（P-8）。
compute_retired_layout() {
  # 後續（Stage 1／2 共用的）task XML 樣板雜湊用 $PYTHON；Stage 3 沒有 bundle 內的 Python，改用主機的 python3。
  PYTHON=python3
  PYTHON_VERSION=""
  PACKAGE_TREE_SHA=""
  RUNTIME_SHA=""

  # 以 P1 的正式實作先核對 tree_sha256 golden（與 Stage 1／2 相同，只是改用主機 python3 與 repo 內的 sw_core）。
  python3 -I -B - "$REPO_ROOT" "$REPO_ROOT/contracts/golden/tree_sha256.ndjson" <<'PY'
import json
import pathlib
import sys
import tempfile

sys.path.insert(0, sys.argv[1])
import sw_core.release_manifest as manifest

golden_path = pathlib.Path(sys.argv[2])
for number, line in enumerate(golden_path.read_text(encoding="utf-8").splitlines(), 1):
    fixture = json.loads(line)
    with tempfile.TemporaryDirectory(prefix=".tree-sha256-") as raw_root:
        root = pathlib.Path(raw_root)
        for relative, content in fixture["files"].items():
            path = root.joinpath(*relative.split("/"))
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8")
        actual = manifest.tree_sha256(str(root))
        if actual != fixture["tree_sha256"]:
            raise SystemExit(f"tree_sha256 golden #{number} 不符：{actual}")
PY

  # D4 (a)：把 skill 與 profiles 複製進版本根的 assets/，並核對出貨位元組與 repo 檔相同。
  python3 -I -B - "$REPO_ROOT" "$VERSION_DIR" <<'PY'
import os
import pathlib
import shutil
import sys

repo, version_dir = (pathlib.Path(value) for value in sys.argv[1:3])
sys.path.insert(0, str(repo))
import sw_core.release_manifest as manifest

source = repo / "sw_core" / "assets"
target = version_dir / "assets"
for relative in ("skill", "profiles"):
    for root, dirs, files in os.walk(source / relative, followlinks=False):
        for name in dirs + files:
            path = pathlib.Path(root) / name
            if path.is_symlink():
                raise SystemExit(f"資產含 symlink，無法建立自含 bundle：{path}")

(target / "skill").mkdir(parents=True)
for name in ("SKILL.md", "SKILL_WINDOWS.md"):
    shutil.copyfile(source / "skill" / name, target / "skill" / name)
    if (target / "skill" / name).read_bytes() != (source / "skill" / name).read_bytes():
        raise SystemExit(f"出貨的 {name} 與 repo 檔不同")
shutil.copytree(source / "profiles", target / "profiles", ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))
if manifest.tree_sha256(str(target / "profiles")) != manifest.tree_sha256(str(source / "profiles")):
    raise SystemExit("出貨的 profiles 與 repo 的 profiles 樹摘要不同")
PY

  PROFILE_TREE_SHA="$(python3 -I -B -c 'import sys; sys.path.insert(0, sys.argv[1]); import sw_core.release_manifest as m; print(m.tree_sha256(sys.argv[2]))' "$REPO_ROOT" "$REPO_ROOT/sw_core/assets/profiles")"
  CLI_SHA="$(sha256_file "$VERSION_DIR/bin/$CLI_NAME")"
  LAUNCHER_SHA="$(sha256_file "$VERSION_DIR/bin/$DAEMON_NAME")"
  SKILL_SHA="$(sha256_file "$REPO_ROOT/sw_core/assets/skill/SKILL.md")"
  SKILL_WINDOWS_SHA="$(sha256_file "$REPO_ROOT/sw_core/assets/skill/SKILL_WINDOWS.md")"
  SUPERVISOR_SHA="$(sha256_file "$REPO_ROOT/sw_core/systemd_units.py")"
  # Rust daemon 的程式碼指紋：bundle 內執行檔 SHA-256 前 12 碼，必須等於編譯期嵌入 CLI 的指紋。
  CODE_FINGERPRINT="$(sha256_file "$VERSION_DIR/bin/$DAEMON_NAME" | cut -c1-12)"
  if [[ "$CODE_FINGERPRINT" != "$EARLY_FP" ]]; then
    echo "mkbundle.sh: 編譯時嵌入的指紋 ${EARLY_FP} 與 bundle 內 Rust daemon 指紋 ${CODE_FINGERPRINT} 不一致" >&2
    exit 1
  fi
}

# 組裝 bundle 根目錄：dev 與 sentinel 共用同一組成（bin/serialwrapd、py/sw_core、SHA256SUMS、release-manifest.json）；
# Stage 3 沒有 py/，改由 compute_retired_layout 組裝資產（其餘的 manifest、SHA256SUMS、symlink 與 schema 驗證共用）。
# dev：實體目錄為 versions/<V>/，bin/ 內以 symlink 指向之；sentinel：扁平佈局直接組裝於 --out 根目錄，bin/ 為實體檔。
# sentinel 僅將 python_cli_delegate.entry 改為 P4 測試 sentinel（非委派守門：任何漏網委派都會寫入 DELEGATED marker 並 exit 97）。
assemble_bundle() {
  SENTINEL_ENTRY=""
  if [[ "$SENTINEL" -eq 1 ]]; then
    VERSION_DIR="$OUT"
    SENTINEL_ENTRY="$REPO_ROOT/tests/contract_blackbox/delegate_sentinel.py"
  else
    VERSION_DIR="$OUT/versions/$VERSION"
    if [[ -e "$VERSION_DIR" ]]; then
      rm -rf -- "$VERSION_DIR"
    fi
  fi
  mkdir -p "$VERSION_DIR/bin" "$OUT/bin"
  cp "$BIN_SRC" "$VERSION_DIR/bin/$CLI_NAME"
  cp "$DAEMON_SRC" "$VERSION_DIR/bin/$DAEMON_NAME"
  chmod +x "$VERSION_DIR/bin/$CLI_NAME"
  chmod +x "$VERSION_DIR/bin/$DAEMON_NAME"
  SHARE_SHA=""
  if [[ -n "$SHARE_SRC" ]]; then
    cp "$SHARE_SRC" "$VERSION_DIR/bin/$SHARE_NAME"
    chmod +x "$VERSION_DIR/bin/$SHARE_NAME"
    SHARE_SHA="$(sha256_file "$VERSION_DIR/bin/$SHARE_NAME")"
  fi
  cp "$REPO_ROOT/packaging/third-party/THIRD-PARTY-LICENSES-$LICENSE_PLATFORM.txt" "$VERSION_DIR/THIRD-PARTY-LICENSES.txt"

  HELPER_NAME=sw-com0com-helper
  HELPER_MANIFEST_PATH=""
  COM0COM_SHA=""
  if [[ -n "$COM0COM_ZIP" ]]; then
    if [[ "$TARGET" == *-windows-* ]]; then
      HELPER_NAME+=.exe
    fi
    HELPER_SRC="$BUILD_DIR/$HELPER_NAME"
    if [[ ! -x "$HELPER_SRC" ]]; then
      echo "mkbundle.sh: cargo build 後仍找不到 com0com helper：$HELPER_SRC" >&2
      exit 1
    fi
    if [[ "$RELEASE_BUNDLE" -eq 1 ]]; then
      split_release_symbols "$HELPER_SRC"
      HELPER_SRC="$SYMBOL_STAGE/$HELPER_NAME"
    fi
    cp "$HELPER_SRC" "$VERSION_DIR/bin/$HELPER_NAME"
    chmod +x "$VERSION_DIR/bin/$HELPER_NAME"
    HELPER_MANIFEST_PATH="bin/$HELPER_NAME"

    COM0COM_DIR="$VERSION_DIR/optional/com0com"
    mkdir -p "$COM0COM_DIR"
    EXTRACT_ARGS=("$COM0COM_ZIP" "$COM0COM_DIR" --provenance "$REPO_ROOT/packaging/com0com/PROVENANCE.json")
    if [[ "$COM0COM_FIXTURE" -eq 1 ]]; then
      EXTRACT_ARGS+=(--fixture)
    fi
    python3 "$REPO_ROOT/scripts/rust/extract_com0com.py" "${EXTRACT_ARGS[@]}"
    cp "$REPO_ROOT/packaging/com0com/LICENSE-GPLv2.txt" "$COM0COM_DIR/"
    cp "$REPO_ROOT/packaging/com0com/SOURCE.md" "$COM0COM_DIR/"
    cp "$REPO_ROOT/packaging/com0com/PROVENANCE.json" "$COM0COM_DIR/"
    COM0COM_SHA="$(python3 "$REPO_ROOT/scripts/rust/com0com_digest.py" "$VERSION_DIR" "optional/com0com/")"
    COM0COM_HELPER_SHA="$(sha256sum "$VERSION_DIR/$HELPER_MANIFEST_PATH" | cut -d ' ' -f 1)"
  fi

  if [[ "$STAGE" == 3 ]]; then
    compute_retired_layout
  else
    compute_python_layout
  fi
  TASK_XML_TEMPLATE_SHA="$("$PYTHON" -I -B - "$REPO_ROOT/crates/sw-pal/src/service_ctl.rs" <<'PY'
import ast
import hashlib
import pathlib
import re
import sys

source = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
start = source.index("pub const TASK_XML_TEMPLATE: &str = concat!(")
match = re.search(r"concat!\((.*?)\n\s*\);", source[start:], re.S)
if match is None:
    raise SystemExit("找不到 TASK_XML_TEMPLATE")
parts = re.findall(r'^\s*("(?:\\.|[^"\\])*")\s*,?\s*$', match.group(1), re.M)
if not parts:
    raise SystemExit("render_task_xml 樣板為空")
template = "".join(ast.literal_eval(part) for part in parts)
print(hashlib.sha256(template.encode("utf-8")).hexdigest())
PY
  )"
  GIT_REVISION="$(git -C "$REPO_ROOT" rev-parse HEAD)"
  CONTRACT_REVISION="$(git -C "$REPO_ROOT" rev-parse HEAD:contracts)"
  MANIFEST="$VERSION_DIR/release-manifest.json"
  # v053 E3 P7：created_at 取 HEAD 的 commit 時間（UTC），同一組執行檔重組時 manifest 位元組不變。
  BUNDLE_CREATED_EPOCH="$(git -C "$REPO_ROOT" log -1 --format=%ct HEAD)"

  BUNDLE_CREATED_EPOCH="$BUNDLE_CREATED_EPOCH" SHARE_HELPER="bin/$SHARE_NAME" SHARE_SHA="$SHARE_SHA" python3 - "$MANIFEST" "$VERSION" "$TARGET" "$GIT_REVISION" "$CONTRACT_REVISION" \
    "$CLI_NAME" "$CLI_SHA" "$PACKAGE_TREE_SHA" "$PYTHON_VERSION" "$LAUNCHER_SHA" \
    "$RUNTIME_SHA" "$SKILL_SHA" "$SKILL_WINDOWS_SHA" "$PROFILE_TREE_SHA" "$SUPERVISOR_SHA" \
    "$TASK_XML_TEMPLATE_SHA" "$COM0COM_SHA" "$HELPER_MANIFEST_PATH" "${COM0COM_HELPER_SHA:-}" "$SENTINEL_ENTRY" \
    "$CODE_FINGERPRINT" "$STAGE" "$DEV" <<'PY'
import datetime
import json
import os
import sys

(
    path,
    version,
    target,
    revision,
    contract_revision,
    cli_name,
    cli_sha,
    package_tree,
    python_version,
    launcher_sha,
    runtime_sha,
    skill_sha,
    skill_windows_sha,
    profiles_sha,
    supervisor_sha,
    task_xml_template_sha,
    com0com_sha,
    com0com_helper,
    com0com_helper_sha,
    sentinel_entry,
    code_fingerprint,
    stage,
    dev,
) = sys.argv[1:24]
python_entry = ["py/bin/python3", "-I", "-B", "-m", "sw_core.cli"]
manifest = {
    "schema_version": 1,
    "bundle_version": version,
    "stage": "rust-2-dev" if stage == "2" else "1A",
    "created_at": datetime.datetime.fromtimestamp(int(os.environ["BUNDLE_CREATED_EPOCH"]), datetime.timezone.utc)
    .isoformat(timespec="seconds").replace("+00:00", "Z"),
    "target": target,
    "git_revision": revision,
    "contract_revision": contract_revision,
    "components": {
        "cli": {
            "implementation": "rust",
            "version": version,
            "git_revision": revision,
            "path": f"bin/{cli_name}",
            "sha256": cli_sha,
        },
        "python_cli_delegate": {
            "entry": python_entry,
            "tree_sha256": package_tree,
            "runtime_python_version": python_version,
        },
        "daemon": {
            "implementation": "python",
            "version": version,
            "git_revision": revision,
            "entry": ["py/bin/python3", "-I", "-B", "py/serialwrapd.py"],
            "state_schema": "python-state-v0",
            "code_fingerprint": code_fingerprint,
            "launcher": {"path": "bin/serialwrapd", "sha256": launcher_sha},
            "runtime": {
                "path": "py/bin/python3",
                "python_version": python_version,
                "sha256": runtime_sha,
            },
            "package": {
                "name": "serialwrap",
                "version": version,
                "wheel_sha256": None,
                "tree_sha256": package_tree,
            },
        },
        "assets": {
            "skill_sha256": skill_sha,
            "skill_windows_sha256": skill_windows_sha,
            "profiles_sha256": profiles_sha,
        },
        "supervisor": {
            "default_mode": "on-demand",
            "definition_sha256": supervisor_sha,
            "task_xml_template_sha256": task_xml_template_sha,
        },
    },
    "pairing": {
        "rule": "exact",
        "cli_version": version,
        "daemon_version": version,
    },
}
if stage == "2":
    # 凍結的 Stage 1 manifest schema 仍要求 entry/runtime/package；保留結構相容欄位，
    # 但 implementation=rust 讓 serialwrapd 直接進 Rust daemon，不使用 Python daemon entry。
    manifest["components"]["daemon"]["implementation"] = "rust"
    manifest["components"]["daemon"]["entry"] = ["bin/serialwrapd"]
    manifest["stage"] = "rust-2-dev" if dev == "1" else "rust-2"
if stage == "3":
    # Stage 3（退役形狀）：stage 為字串 "3"、帶靜態退役標記；沒有 python_cli_delegate，daemon 只有 Rust launcher
    # code_fingerprint 與 state_schema（沒有 entry／runtime／package）。退役不改變 state 格式；缺 state_schema 時，
    # 由既有安裝升級的 setup 會以 state_schema_incompatible 拒絕。dev 建置另帶 dev_build: true，
    # release 建置不帶這個鍵（T3 拒收 dev 建置當候選 B；D11 (b)）。
    daemon = manifest["components"]["daemon"]
    manifest["stage"] = "3"
    manifest["retirement"] = {"python_daemon": "removed"}
    del manifest["components"]["python_cli_delegate"]
    manifest["components"]["daemon"] = {
        "implementation": "rust",
        "version": daemon["version"],
        "git_revision": daemon["git_revision"],
        "launcher": daemon["launcher"],
        "code_fingerprint": daemon["code_fingerprint"],
        "state_schema": daemon["state_schema"],
    }
    if dev == "1":
        manifest["dev_build"] = True
if com0com_sha:
    manifest["components"]["com0com"] = {
        "optional": True,
        "default_selected": False,
        "requires_elevation": True,
        "experimental": True,
        "version": "3.0.0.0",
        "path": "optional/com0com/",
        "sha256": com0com_sha,
        "license": "GPL-2.0",
        "license_file": "optional/com0com/LICENSE-GPLv2.txt",
        "source_offer_file": "optional/com0com/SOURCE.md",
        "provenance_file": "optional/com0com/PROVENANCE.json",
        "helper": {"path": com0com_helper, "sha256": com0com_helper_sha},
        "default_pair": ["COM20", "COM21"],
    }
if os.environ["SHARE_SHA"]:
    manifest["components"]["share"] = {"helper": {"path": os.environ["SHARE_HELPER"], "sha256": os.environ["SHARE_SHA"]}}
if sentinel_entry:
    # sentinel 佈局：組成與 dev 相同，僅委派入口改為 sentinel；stage 標示 rust-1b-dev 供管理面測試辨識。
    manifest["stage"] = "rust-1b-dev"
    manifest["components"]["python_cli_delegate"]["entry"] = ["py/bin/python3", "-I", sentinel_entry]
with open(path, "w", encoding="utf-8") as handle:
    json.dump(manifest, handle, ensure_ascii=False, indent=2, sort_keys=True)
    handle.write("\n")
PY

  # sentinel 的 bin/ 為實體檔，不建立指向 versions/ 的 symlink。
  if [[ "$SENTINEL" -eq 0 ]]; then
    ln -sfn "../versions/$VERSION/bin/$CLI_NAME" "$OUT/bin/$CLI_NAME"
    ln -sfn "../versions/$VERSION/bin/$DAEMON_NAME" "$OUT/bin/$DAEMON_NAME"
    if [[ "$(realpath "$OUT/bin/$CLI_NAME")" != "$(realpath "$VERSION_DIR/bin/$CLI_NAME")" ]]; then
      echo "mkbundle.sh: bin/$CLI_NAME symlink 未指向 versions/$VERSION/bin/$CLI_NAME" >&2
      exit 1
    fi
    if [[ "$(realpath "$OUT/bin/$DAEMON_NAME")" != "$(realpath "$VERSION_DIR/bin/$DAEMON_NAME")" ]]; then
      echo "mkbundle.sh: bin/$DAEMON_NAME symlink 未指向 versions/$VERSION/bin/$DAEMON_NAME" >&2
      exit 1
    fi
  fi

  if find "$VERSION_DIR" -type l -print -quit | grep -q .; then
    echo "mkbundle.sh: dev bundle 不得含 symlink：$(find "$VERSION_DIR" -type l -print -quit)" >&2
    exit 1
  fi

  python3 - "$VERSION_DIR" <<'PY'
import hashlib
import os
import pathlib
import sys

root = pathlib.Path(sys.argv[1])
rows = []
for directory, names, files in os.walk(root, followlinks=False):
    for name in names + files:
        path = pathlib.Path(directory) / name
        if path.is_symlink():
            raise SystemExit(f"dev bundle 不得含 symlink：{path}")
    for name in files:
        path = pathlib.Path(directory) / name
        relative = path.relative_to(root).as_posix()
        # 僅 release-manifest.json 與 SHA256SUMS 本身豁免；其餘每個檔案（含 sentinel 扁平佈局根目錄的 .mkbundle-owner）都必須列入，
        # 與 Rust 驗證器 verify_bundle 的不變量一致（缺列即 CHECKSUM_VERIFY_FAILED）。owner marker 仍由 OWNER_MARKER 守護覆寫拒絕。
        if relative in {"release-manifest.json", "SHA256SUMS"}:
            continue
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        rows.append((relative, digest))
rows.sort(key=lambda item: item[0].encode("utf-8"))
with (root / "SHA256SUMS").open("w", encoding="utf-8", newline="\n") as handle:
    for relative, digest in rows:
        handle.write(f"{digest}  {relative}\n")
PY

  SCHEMA="$REPO_ROOT/contracts/release_manifest.schema.json"
  if [[ ! -f "$SCHEMA" ]]; then
    echo "mkbundle.sh: P1 contracts 缺少 $SCHEMA" >&2
    exit 1
  fi
  python3 - "$SCHEMA" "$MANIFEST" <<'PY'
import json
import sys

import jsonschema

with open(sys.argv[1], encoding="utf-8") as handle:
    schema = json.load(handle)
with open(sys.argv[2], encoding="utf-8") as handle:
    document = json.load(handle)
validator = jsonschema.validators.validator_for(schema)(schema)
errors = sorted(validator.iter_errors(document), key=lambda error: list(error.absolute_path))
if errors:
    for error in errors:
        print(f"{list(error.absolute_path)}: {error.message}", file=sys.stderr)
    raise SystemExit(1)
PY
}

# 正式候選：版本根 bin/ 每個執行檔的 .debug 與 SYMBOLS.json 寫到符號目錄，並核對 build-id 與雜湊（stdout 只留 bundle 路徑）。
write_release_symbols() {
  local binary
  refuse_foreign_symbols_out
  if [[ -d "$SYMBOLS_OUT" ]]; then
    find "$SYMBOLS_OUT" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +
  fi
  mkdir -p "$SYMBOLS_OUT"
  printf 'mkbundle.sh 建立的符號目錄；非空且無此檔案者會被拒絕覆寫\n' > "$SYMBOLS_OUT/$OWNER_MARKER"
  for binary in "$VERSION_DIR"/bin/*; do
    cp -- "$SYMBOL_STAGE/$(basename -- "$binary").debug" "$SYMBOLS_OUT/"
  done
  python3 "$REPO_ROOT/scripts/rust/release_symbols.py" write-manifest --platform linux --version "$VERSION" \
    --bin-dir "$VERSION_DIR/bin" --symbols-dir "$SYMBOLS_OUT" >&2
  python3 "$REPO_ROOT/scripts/rust/release_symbols.py" verify-dir --platform linux --version "$VERSION" \
    --bin-dir "$VERSION_DIR/bin" --symbols-dir "$SYMBOLS_OUT" >&2
}

assemble_bundle
if [[ "$RELEASE_BUNDLE" -eq 1 ]]; then
  write_release_symbols
fi
require_clean_release_source

printf '%s\n' "$OUT"
