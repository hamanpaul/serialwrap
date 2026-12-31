#!/usr/bin/env bash
# serialwrap 安裝程式（OD-50）：安裝 Rust bundle 並執行 `<bundle>/bin/serialwrap setup`。
# 預設從 GitHub release 下載 bundle tarball 與 SHA256SUMS 並驗證；`--bundle` 供離線／開發安裝。
# 0.5.3 起 release 同時提供 .tar.xz 與 .tar.gz（內容逐檔相同）：主機有 xz 且 SHA256SUMS 列了 xz 才取 xz，否則取 gzip。
# 執行 setup 前檢查系統需求（x86_64、glibc ≥ 2.39、/usr/bin/python3.12），不符時 rc=2 且不改動任何東西。
# 退役包（不含 Python daemon，1.0.0 起）安裝成功後移除舊 pipx 安裝；0.5.x 只提示（見 remove_legacy_pipx）。
# python3.12 只有內附 Python runtime 的包需要：0.5.x 以前一律需要，在下載前檢查；之後的版本看實際取得的包（見 bundle_is_retired）。
set -euo pipefail

DEFAULT_RELEASE_BASE_URL="https://github.com/hamanpaul/serialwrap/releases"
MIN_GLIBC="2.39"
PYTHON312_DEFAULT="/usr/bin/python3.12"

usage() {
  cat <<'EOF'
用法（Usage）：
  install.sh [--version X.Y.Z] [--] [setup 參數...]
  install.sh --bundle <目錄、.tar.xz 或 .tar.gz> [--] [setup 參數...]
  install.sh -h | --help

安裝 serialwrap Rust bundle，然後執行 `<bundle>/bin/serialwrap setup [setup 參數...]`，
回傳 setup 的 exit code。

選項（Options）：
  --version X.Y.Z   安裝指定 release 版本；未指定時取最新 release（解析 releases/latest 的 redirect）。
  --bundle <路徑>   離線／開發安裝：<路徑> 為已解開的 bundle 目錄、bundle .tar.xz 或 .tar.gz，不下載。
                    開發者可先建 bundle：
                      scripts/rust/mkbundle.sh --release-bundle --profile release --stage 3 --out <dir>
  --                之後的參數原樣轉交給 `serialwrap setup`（未知參數亦會轉交，例如 --user、--on-demand）。
  -h, --help        顯示本說明。

下載（Download）：
  從 https://github.com/hamanpaul/serialwrap/releases 先下載 SHA256SUMS，再下載
  serialwrap-<版本>-linux-x86_64.tar.xz（主機有 xz 且 SHA256SUMS 列了它時；體積較小）
  或 serialwrap-<版本>-linux-x86_64.tar.gz（其他情況，含 0.5.2 以前只有 gzip 的 release）
  （curl；沒有 curl 時用 wget），以 SHA256SUMS 中該檔的列驗證；不符立即失敗、不改抓另一種格式、不執行 setup。
  基底 URL 可由環境變數 SERIALWRAP_RELEASE_BASE_URL 覆寫。

系統需求（Requirements，執行 setup 前檢查，不符時 exit 2 且不改動任何東西）：
  - 架構 x86_64
  - glibc >= 2.39（Ubuntu 24.04 以上）
  - /usr/bin/python3.12（bundle 內附的 Python runtime 綁定此直譯器；0.5.x 以前一律需要，
    之後的版本若 bundle 已標記不含 Python daemon 就不需要）

舊版 pipx 安裝（0.3.x）：直接執行本程式即可升級，入口改由 bundle 接管。
  - 安裝不含 Python daemon 的版本（1.0.0 起）：setup 成功後自動移除 pipx 的 serialwrap（只有這一個套件）。
    入口尚未指向新版本、仍有行程使用舊安裝，或無法確認目錄內容時會保留並說明原因。
    設定、狀態、WAL、其他 pipx 套件與前一個 bundle 版本都不受影響。
  - 安裝 0.5.x 以前的版本：只提示可執行 `pipx uninstall serialwrap`，不會自動移除。
EOF
}

log() { printf '[serialwrap] %s\n' "$*"; }
err() { printf '[serialwrap] %s\n' "$*" >&2; }
die() { local rc="$1"; shift; err "$*"; exit "$rc"; }

VERSION=""
BUNDLE=""
SETUP_ARGS=()
while (($#)); do
  case "$1" in
    -h|--help) usage; exit 0 ;;
    --version)
      (($# >= 2)) || die 2 "--version 缺少版本參數（missing version）"
      VERSION="$2"; shift 2 ;;
    --version=*) VERSION="${1#--version=}"; shift ;;
    --bundle)
      (($# >= 2)) || die 2 "--bundle 缺少路徑參數（missing bundle path）"
      BUNDLE="$2"; shift 2 ;;
    --bundle=*) BUNDLE="${1#--bundle=}"; shift ;;
    --) shift; SETUP_ARGS+=("$@"); break ;;
    *) SETUP_ARGS+=("$1"); shift ;;
  esac
done

if [[ -n "$VERSION" && -n "$BUNDLE" ]]; then
  die 2 "--version 與 --bundle 不可並用（mutually exclusive）"
fi
if [[ -n "$VERSION" && ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  die 2 "--version 必須為 X.Y.Z（invalid version）：$VERSION"
fi

# ---------- 系統需求 ----------
# 探測值可由 SERIALWRAP_INSTALL_ARCH／SERIALWRAP_INSTALL_GLIBC／SERIALWRAP_INSTALL_PYTHON312 覆寫（測試用）；預設一律實際探測。
detect_glibc() {
  local line=""
  line="$(getconf GNU_LIBC_VERSION 2>/dev/null || true)"
  if [[ "$line" =~ ([0-9]+\.[0-9]+) ]]; then
    printf '%s\n' "${BASH_REMATCH[1]}"
    return
  fi
  line="$(ldd --version 2>/dev/null | head -n 1 || true)"
  if [[ "$line" =~ ([0-9]+\.[0-9]+)[[:space:]]*$ ]]; then
    printf '%s\n' "${BASH_REMATCH[1]}"
  fi
}

# version_ge A B：A >= B（MAJOR.MINOR 數值比較）
version_ge() {
  local a_major="${1%%.*}" a_minor="${1#*.}" b_major="${2%%.*}" b_minor="${2#*.}"
  a_minor="${a_minor%%.*}"
  b_minor="${b_minor%%.*}"
  ((10#$a_major > 10#$b_major || (10#$a_major == 10#$b_major && 10#$a_minor >= 10#$b_minor)))
}

# 0.5.x 以前的 release 一律內附 Python runtime，不必下載就知道需要 python3.12。
version_needs_python312() { ! version_ge "$1" 0.6; }

PYTHON312_FAILURE=""
python312_missing() {
  local python312="${SERIALWRAP_INSTALL_PYTHON312:-$PYTHON312_DEFAULT}"
  [[ ! -x "$python312" ]] || return 1
  PYTHON312_FAILURE="缺少 Python 3.12（python3.12 not found）：${python312} 不存在或不可執行；bundle 內附的 Python runtime 需要它（Ubuntu：sudo apt install python3.12）"
}

fail_requirements() {
  err "系統需求不符，未安裝、未改動任何東西（requirement not met）："
  local item
  for item in "$@"; do
    err "  - $item"
  done
  exit 2
}

check_requirements() {
  local failures=() arch glibc
  arch="${SERIALWRAP_INSTALL_ARCH:-$(uname -m)}"
  if [[ "$arch" != x86_64 ]]; then
    failures+=("架構不符（arch）：偵測到 ${arch:-unknown}，需要 x86_64")
  fi
  glibc="${SERIALWRAP_INSTALL_GLIBC:-$(detect_glibc)}"
  if [[ ! "$glibc" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]]; then
    failures+=("無法判定 glibc 版本（glibc version unknown）：偵測到 '${glibc}'，需要 glibc >= ${MIN_GLIBC}（Ubuntu 24.04 以上）")
  elif ! version_ge "$glibc" "$MIN_GLIBC"; then
    failures+=("glibc 版本過舊（glibc too old）：偵測到 ${glibc}，需要 >= ${MIN_GLIBC}（Ubuntu 24.04 以上）")
  fi
  if [[ -n "$VERSION" ]] && version_needs_python312 "$VERSION" && python312_missing; then
    failures+=("$PYTHON312_FAILURE")
  fi
  if ((${#failures[@]})); then
    fail_requirements "${failures[@]}"
  fi
}

require_python312() {
  if python312_missing; then
    fail_requirements "$PYTHON312_FAILURE"
  fi
}

# bundle_is_retired ROOT：只有唯一的 release-manifest.json 明確標記 Stage 3＋Python daemon 已移除、且版本目錄沒有 py/ 才成立；
# 讀不到、未標記或形狀不明一律視為仍需要 python3.12。此時尚無可用的 JSON 工具，去掉空白後比對正式建包寫出的鍵值。
BUNDLE_MANIFEST=""
bundle_is_retired() {
  local candidate manifests=() text
  for candidate in "$1/release-manifest.json" "$1"/versions/*/release-manifest.json; do
    [[ -f "$candidate" ]] && manifests+=("$candidate")
  done
  ((${#manifests[@]} == 1)) || return 1
  BUNDLE_MANIFEST="${manifests[0]}"
  local version_dir="${manifests[0]%/*}"
  [[ ! -e "$version_dir/py" && ! -L "$version_dir/py" ]] || return 1
  text="$(tr -d '[:space:]' < "${manifests[0]}")" || return 1
  [[ "$text" != *'"stage":"rust-'* && "$text" == *'"state_schema":"'* ]] || return 1
  [[ "$text" != *'"dev_build":'* ]] || return 1  # 開發用候選包不觸發免 Python 與清理
  [[ "$text" == *'"retirement":{"python_daemon":"removed"}'* && "$text" == *'"stage":"3"'* ]]
}

check_requirements

# ---------- 下載工具 ----------
DOWNLOADER=""
select_downloader() {
  local want="${SERIALWRAP_INSTALL_DOWNLOADER:-auto}"
  case "$want" in
    auto)
      if command -v curl >/dev/null 2>&1; then DOWNLOADER=curl
      elif command -v wget >/dev/null 2>&1; then DOWNLOADER=wget
      fi ;;
    curl|wget) command -v "$want" >/dev/null 2>&1 && DOWNLOADER="$want" ;;
    *) die 2 "SERIALWRAP_INSTALL_DOWNLOADER 僅支援 auto、curl、wget：$want" ;;
  esac
  [[ -n "$DOWNLOADER" ]] || die 2 "需要 curl 或 wget 才能下載 release（requirement not met: curl/wget）；或改用 --bundle 離線安裝"
}

# fetch URL DEST：下載到檔案，HTTP 錯誤即失敗
fetch() {
  if [[ "$DOWNLOADER" == curl ]]; then
    curl -fsSL --retry 2 -o "$2" "$1"
  else
    wget -q -O "$2" "$1"
  fi
}

# resolve_latest BASE：以 <BASE>/latest 的 redirect（.../tag/vX.Y.Z）解析最新版本
resolve_latest() {
  local effective="" tag=""
  if [[ "$DOWNLOADER" == curl ]]; then
    effective="$(curl -fsSL -o /dev/null -w '%{url_effective}' "$1/latest")" || return 1
  else
    effective="$(wget -O /dev/null --server-response "$1/latest" 2>&1 \
      | awk 'tolower($1) == "location:" { loc = $2 } END { print loc }' | tr -d '\r')"
  fi
  tag="${effective##*/tag/}"
  [[ "$effective" == */tag/* && "$tag" =~ ^v?[0-9]+\.[0-9]+\.[0-9]+$ ]] || return 1
  printf '%s\n' "${tag#v}"
}

# ---------- 暫存目錄 ----------
WORK=""
RENAMED_FROM=""
RENAMED_TO=""
cleanup() {
  if [[ -n "$RENAMED_TO" && -d "$RENAMED_TO" && ! -e "$RENAMED_FROM" ]]; then
    mv -T -- "$RENAMED_TO" "$RENAMED_FROM" || true
  fi
  if [[ -n "$WORK" && -d "$WORK" ]]; then
    rm -rf -- "$WORK"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

make_work() {
  [[ -n "$WORK" ]] || WORK="$(mktemp -d "${TMPDIR:-/tmp}/serialwrap-install.XXXXXX")"
}

# locate_bundle DIR：DIR 本身或其唯一子目錄含 bin/serialwrap 者
locate_bundle() {
  local dir="$1" candidates=()
  if [[ -x "$dir/bin/serialwrap" ]]; then
    printf '%s\n' "$dir"
    return 0
  fi
  local sub
  for sub in "$dir"/*/; do
    [[ -x "${sub}bin/serialwrap" ]] && candidates+=("${sub%/}")
  done
  if ((${#candidates[@]} == 1)); then
    printf '%s\n' "${candidates[0]}"
    return 0
  fi
  return 1
}

have_xz() { command -v xz >/dev/null 2>&1; }

# extract_tarball TARBALL：解到暫存目錄並設定 BUNDLE_ROOT（.tar.xz 用 xz，其餘視為 gzip）
extract_tarball() {
  local flag=-z
  if [[ "$1" == *.tar.xz || "$1" == *.txz ]]; then
    have_xz || die 2 "解開 .tar.xz 需要 xz（xz not found）：請安裝 xz-utils，或改用同版的 .tar.gz：$1"
    flag=-J
  fi
  make_work
  local dest="$WORK/bundle"
  mkdir -p "$dest"
  tar -x "$flag" -f "$1" -C "$dest" --no-same-owner || die 1 "解開 bundle 失敗（extract failed）：$1"
  if ! BUNDLE_ROOT="$(locate_bundle "$dest")"; then
    if compgen -G "$dest/bin/serialwrap" >/dev/null || compgen -G "$dest/*/bin/serialwrap" >/dev/null; then
      die 2 "暫存目錄無法執行 bin/serialwrap（noexec?）：${WORK}；請以 TMPDIR=<可執行的目錄> 重新執行"
    fi
    die 2 "bundle 內找不到 bin/serialwrap（invalid bundle）：$1"
  fi
}

verify_sha256() {
  local file="$1" sums="$2" name="$3" expected="" actual=""
  expected="$(awk -v n="$name" '{ f = $2; sub(/^\*/, "", f) } f == n && NF == 2 { print tolower($1); exit }' "$sums")"
  if [[ ! "$expected" =~ ^[0-9a-f]{64}$ ]]; then
    die 1 "SHA256SUMS 沒有 ${name} 的列（checksum entry missing），停止安裝、未執行 setup"
  fi
  actual="$(sha256sum -- "$file" | awk '{ print $1 }')"
  if [[ "$actual" != "$expected" ]]; then
    die 1 "SHA256 驗證失敗（checksum mismatch）：${name} 預期 ${expected}，實際 ${actual}；停止安裝、未執行 setup"
  fi
  log "SHA256 驗證通過（checksum OK）：${name}"
}

download_bundle() {
  select_downloader
  local base="${SERIALWRAP_RELEASE_BASE_URL:-$DEFAULT_RELEASE_BASE_URL}"
  base="${base%/}"
  if [[ -z "$VERSION" ]]; then
    VERSION="$(resolve_latest "$base")" \
      || die 1 "無法解析最新 release 版本（cannot resolve latest release）：${base}/latest；可改用 --version X.Y.Z"
    log "最新 release（latest）：${VERSION}"
    if version_needs_python312 "$VERSION"; then
      require_python312
    fi
  fi
  local stem="serialwrap-${VERSION}-linux-x86_64"
  local url="${base}/download/v${VERSION}"
  make_work
  # 先取 SHA256SUMS：它決定 release 有沒有 xz，也是之後驗證的依據。
  fetch "${url}/SHA256SUMS" "$WORK/SHA256SUMS" \
    || die 1 "下載 SHA256SUMS 失敗（download failed）：${url}/SHA256SUMS；未驗證不安裝（Linux bundle 自 0.4.0 起提供）"
  local name="${stem}.tar.gz"
  if have_xz && awk -v n="${stem}.tar.xz" '{ f = $2; sub(/^\*/, "", f) } f == n && NF == 2 { found = 1 } END { exit !found }' "$WORK/SHA256SUMS"; then
    name="${stem}.tar.xz"
  fi
  log "下載（download）：${url}/${name}"
  fetch "${url}/${name}" "$WORK/$name" \
    || die 1 "下載 bundle 失敗（download failed）：${url}/${name}（Linux bundle 自 0.4.0 起提供）"
  verify_sha256 "$WORK/$name" "$WORK/SHA256SUMS" "$name"
  extract_tarball "$WORK/$name"
}

# ---------- 取得 bundle ----------
BUNDLE_ROOT=""
if [[ -n "$BUNDLE" ]]; then
  if [[ -d "$BUNDLE" ]]; then
    BUNDLE_ROOT="$(locate_bundle "$BUNDLE")" || die 2 "bundle 目錄內找不到可執行的 bin/serialwrap（invalid bundle）：$BUNDLE"
  elif [[ -f "$BUNDLE" ]]; then
    extract_tarball "$BUNDLE"
  else
    die 2 "--bundle 路徑不存在（not found）：$BUNDLE"
  fi
else
  download_bundle
fi

# 尚未執行 setup；下載內容只在暫存目錄，離開時清除。
BUNDLE_RETIRED=0
if bundle_is_retired "$BUNDLE_ROOT"; then
  BUNDLE_RETIRED=1
else
  require_python312
fi

# ---------- setup ----------
detect_legacy_pipx() {
  if [[ -d "${PIPX_HOME:-$HOME/.local/pipx}/venvs/serialwrap" || -d "$HOME/.local/share/pipx/venvs/serialwrap" ]]; then
    return 0
  fi
  command -v pipx >/dev/null 2>&1 || return 1
  pipx list --short 2>/dev/null | awk '$1 == "serialwrap" { found = 1 } END { exit !found }'
}

# ---------- 移除舊 pipx 安裝（只在退役包安裝成功後） ----------
# 只處理 pipx 的 serialwrap 這一個 venv；任何一項條件不成立就保留並說明原因，不影響安裝結果。
ENTRY_DIR="$HOME/.local/bin"
ENTRY_NAMES=(serialwrap serialwrapd)
NEW_VERSION=""

keep_legacy() { log "保留舊版 pipx 安裝（legacy pipx install kept）：$1：$2"; }

# legacy_venvs：列出存在的舊 venv；PIPX_HOME 與兩個預設位置，經 symlink 指到同一處的只列一次。
legacy_venvs() {
  local home real seen=""
  for home in "${PIPX_HOME:-}" "$HOME/.local/pipx" "$HOME/.local/share/pipx"; do
    [[ -n "$home" ]] || continue
    [[ -e "$home/venvs/serialwrap" || -L "$home/venvs/serialwrap" ]] || continue
    real="$(readlink -f -- "$home/venvs")" || continue
    [[ "$seen" != *"|$real|"* ]] || continue
    seen+="|$real|"
    printf '%s\n' "$home/venvs/serialwrap"
  done
}

entry_version_ok() {
  local line
  line="$("$ENTRY_DIR/serialwrap" --version </dev/null 2>/dev/null)" || return 1
  [[ "$line" == "serialwrap $NEW_VERSION" || "$line" == "serialwrap $NEW_VERSION "* ]]
}

# entries_on_new_bundle：兩個入口都是 symlink、解析到同一個 versions/<版本>/，且該目錄就是本次安裝的包（manifest 逐位元組相同）。
entries_on_new_bundle() {
  local name target dir="" version_dir=""
  for name in "${ENTRY_NAMES[@]}"; do
    [[ -L "$ENTRY_DIR/$name" ]] || return 1
    target="$(readlink -f -- "$ENTRY_DIR/$name")" || return 1
    dir="${target%"/bin/$name"}"
    [[ -x "$target" && "$dir" == */versions/* && "$target" == "$dir/bin/$name" ]] || return 1
    [[ -z "$version_dir" || "$dir" == "$version_dir" ]] || return 1
    version_dir="$dir"
  done
  cmp -s -- "$BUNDLE_MANIFEST" "$version_dir/release-manifest.json" || return 1
  NEW_VERSION="${version_dir##*/}"
  entry_version_ok
}

# venv_users 路徑...：列出命令列、執行檔、工作目錄、開啟的檔案或記憶體映射用到這些目錄的 PID。
# venv 的 python 是指向系統直譯器的 symlink，只看 exe 會漏掉，必須連命令列一起看；樣式由 stdin 傳入，grep 不會比對到自己。
venv_users() {
  local patterns
  patterns="$(printf '%s/\n' "$@")"
  {
    grep -laF -f - /proc/[0-9]*/cmdline /proc/[0-9]*/maps <<<"$patterns" 2>/dev/null || true
    find /proc/[0-9]*/exe /proc/[0-9]*/cwd /proc/[0-9]*/fd -maxdepth 1 -type l -printf '%p %l/\n' 2>/dev/null \
      | grep -F -f <(printf '%s\n' "$patterns") || true
    relative_argv_users "$@"
  } | awk -F/ '$3 ~ /^[0-9]+$/ { print $3 }' | sort -un
}

# relative_argv_users：以相對路徑啟動的行程，命令列看不到完整路徑；
# 用目前的工作目錄與啟動時環境記下的 PWD（之後 chdir 也不會變）各還原一次。
relative_argv_users() {
  local proc base arg path dir argv bases
  for proc in /proc/[0-9]*; do
    argv=()
    { mapfile -t -d '' -n 2 argv < "$proc/cmdline"; } 2>/dev/null || continue
    for arg in "${argv[@]}"; do
      [[ "$arg" == */* && "$arg" != /* ]] || continue
      bases=()
      base="$(readlink -- "$proc/cwd" 2>/dev/null)" && bases+=("$base")
      base="$({ tr '\0' '\n' < "$proc/environ" | sed -n 's/^PWD=//p' | head -n 1; } 2>/dev/null)" || true
      [[ "$base" != /* ]] || bases+=("$base")
      for base in ${bases[@]+"${bases[@]}"}; do
        path="$(realpath -ms -- "$base/$arg" 2>/dev/null)" || continue
        for dir in "$@"; do
          [[ "$path" != "$dir/"* ]] || printf '%s/argv\n' "$proc"
        done
      done
    done
  done
}

# venv_is_serialwrap：pipx 自己記錄的主套件是 serialwrap，且裝有 sw_core，兩者都成立才算。
# 路徑一律加引號，只有 python* 這一段當樣式展開；PIPX_HOME 可能含 [] 之類的字元。
venv_is_serialwrap() {
  local text package
  text="$(tr -d '[:space:]' < "$1/pipx_metadata.json" 2>/dev/null)" || return 1
  # 只看 main_package 自己的 package：別的套件可能以 `pipx inject` 加入 serialwrap。
  [[ "$text" == *'"main_package":{'* ]] || return 1
  text="${text#*'"main_package":{'}"
  [[ "$text" == *'"package":"'* && "${text#*'"package":"'}" == 'serialwrap"'* ]] || return 1
  for package in "$1"/lib/python*/site-packages/sw_core; do
    [[ -d "$package" ]] && return 0
  done
  return 1
}

# remove_legacy_venv：不呼叫 `pipx uninstall`——它會連同 ~/.local/bin 的同名入口一起刪，而入口已屬於新版。
# 先改名讓舊入口無法再啟動，複查沒有行程使用後才刪除；使用中就改回原名。
remove_legacy_venv() {
  local venv="$1" parent real aside users name link
  parent="$(readlink -f -- "${venv%/*}")" || parent=""
  real="$parent/serialwrap"
  if [[ -L "$venv" || ! -d "$venv" || "$parent" != */venvs ]]; then
    keep_legacy "$venv" "不是名為 venvs/serialwrap 的實體目錄（symlink 不處理）"
    return 0
  fi
  if ! venv_is_serialwrap "$real"; then
    keep_legacy "$venv" "無法確認是 pipx 安裝的 serialwrap（需要 pipx_metadata.json 與 sw_core）"
    return 0
  fi
  if [[ ! -r /proc/self/cmdline ]]; then
    keep_legacy "$venv" "無法讀取 /proc，不能確認是否仍在使用中"
    return 0
  fi
  users="$(venv_users "$venv" "$real" | paste -sd, -)"
  if [[ -z "$users" ]]; then
    aside="$parent/.serialwrap-removing.$$"
    RENAMED_FROM="$real" RENAMED_TO="$aside"  # 複查期間被中斷時由 cleanup 改回原名
    if [[ -e "$aside" || -L "$aside" ]] || ! mv -T -- "$real" "$aside" 2>/dev/null; then
      keep_legacy "$venv" "無法改名，請自行執行 \`pipx uninstall serialwrap\`"
      return 0
    fi
    users="$(venv_users "$venv" "$real" "$aside" | paste -sd, -)"
    if [[ -n "$users" ]] && ! mv -T -- "$aside" "$real"; then
      keep_legacy "$aside" "仍有行程使用中（PID ${users}），且無法改回原名 $real"
      return 0
    fi
    RENAMED_TO=""
  fi
  if [[ -n "$users" ]]; then
    keep_legacy "$venv" "仍有行程使用中（PID ${users}）；結束後可執行 \`pipx uninstall serialwrap\`"
    return 0
  fi
  rm -rf --one-file-system -- "$aside" || true
  if [[ -e "$aside" ]]; then
    keep_legacy "$aside" "未能完整刪除，請自行檢查"
    return 0
  fi
  # 自訂 PIPX_BIN_DIR 時，舊入口會留在那裡並失效；只移除指向這個 venv 的連結。
  if [[ -n "${PIPX_BIN_DIR:-}" ]]; then
    for name in "${ENTRY_NAMES[@]}"; do
      link="$(readlink -- "$PIPX_BIN_DIR/$name" 2>/dev/null)" || continue
      if [[ "$link" == "$venv/"* || "$link" == "$real/"* ]]; then
        rm -f -- "$PIPX_BIN_DIR/$name" 2>/dev/null || log "舊入口已失效但無法移除，請自行刪除：$PIPX_BIN_DIR/$name"
      fi
    done
  fi
  log "已移除舊版 pipx 安裝（legacy pipx install removed）：$venv"
}

# remove_leftovers：上次改名後被中斷、沒刪完的目錄（改名前已確認過身分）。
remove_leftovers() {
  local home real dir
  for home in "${PIPX_HOME:-}" "$HOME/.local/pipx" "$HOME/.local/share/pipx"; do
    [[ -n "$home" ]] && real="$(readlink -f -- "$home/venvs")" || continue
    for dir in "$real"/.serialwrap-removing.[0-9]*; do
      # 只處理本腳本命名的目錄；使用者改過名的備份（例如 .123.bak）不動。
      [[ "${dir##*/}" =~ ^\.serialwrap-removing\.[0-9]+$ ]] || continue
      [[ -d "$dir" && ! -L "$dir" && -z "$(venv_users "$dir")" ]] || continue
      # 名稱相同也可能是使用者自己的目錄；認不出身分（含上次刪到一半的）就保留。
      if ! venv_is_serialwrap "$dir"; then
        log "無法確認是 pipx 安裝的 serialwrap，保留：$dir（不需要時請自行刪除）"
        continue
      fi
      rm -rf --one-file-system -- "$dir" || log "未能完整刪除，請自行檢查：$dir"
    done
  done
}

# remove_legacy_pipx：清理結果不影響安裝結果。
remove_legacy_pipx() {
  local venvs=() venv
  remove_leftovers
  mapfile -t venvs < <(legacy_venvs)
  if ((${#venvs[@]} == 0)); then
    if detect_legacy_pipx; then
      keep_legacy "pipx" "找不到 venv 目錄，請自行執行 \`pipx uninstall serialwrap\`"
    fi
    return 0
  fi
  if ! entries_on_new_bundle; then
    for venv in "${venvs[@]}"; do
      keep_legacy "$venv" "$ENTRY_DIR 的入口尚未指向本次安裝的版本"
    done
    return 0
  fi
  for venv in "${venvs[@]}"; do
    remove_legacy_venv "$venv"
  done
}

log "執行（run）：${BUNDLE_ROOT}/bin/serialwrap setup ${SETUP_ARGS[*]-}"
rc=0
"$BUNDLE_ROOT/bin/serialwrap" setup ${SETUP_ARGS[@]+"${SETUP_ARGS[@]}"} || rc=$?
if ((rc == 0 && BUNDLE_RETIRED)); then
  remove_legacy_pipx
elif ((rc == 0)) && detect_legacy_pipx; then
  log "偵測到舊版 pipx 安裝（legacy pipx install）；入口已由 bundle 接管。"
  log "確認新版運作正常後，可執行 \`pipx uninstall serialwrap\` 移除舊版（本程式不會自動移除）。"
fi
exit "$rc"
