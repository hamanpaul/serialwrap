#!/usr/bin/env bash
# 可重現建置核對（v053 裁決「執行檔瘦身」R8）：同一個 commit 取出到兩個不同名稱、不同深度的目錄，
# 各用獨立的 CARGO_TARGET_DIR 跑一次 `mkbundle.sh --release-bundle`，比對放進安裝包的（剝除後）執行檔與分離的除錯符號檔
# （`<執行檔>.debug`、SYMBOLS.json）逐位元組是否相同。
#
# 來源以 `git clone --no-checkout`＋`checkout --detach` 取出：mkbundle.sh 的正式候選要求可核對的 Git 工作樹
# （require_clean_release_source），`git archive` 展開的目錄沒有 .git，每次都會以 exit 3 停在建置之前（V053-16bb798-3）。
# clone 對本機路徑以硬連結共用物件，不複製歷史，也不改動原儲存庫（沒有 worktree add、沒有 refs 變更）。
#
# 範圍：同一台機器、同一個 CARGO_HOME。registry 相依的原始碼路徑（panic 位置字串）含 CARGO_HOME，跨機器的可重現不在這裡驗證。
# 不改動工作樹；所有產物都在 --work 之下（預設是新建的暫存目錄，結束後保留，由呼叫端清理）。
#
# 用法：scripts/rust/check_reproducible_build.sh [--ref <commit>] [--work <不存在或空的目錄>]
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
REF="HEAD"
WORK=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --ref) REF="${2:?--ref 缺少 commit}"; shift 2 ;;
    --work) WORK="${2:?--work 缺少目錄}"; shift 2 ;;
    -h|--help) sed -n '2,13p' "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "check_reproducible_build.sh: 未知參數 $1" >&2; exit 2 ;;
  esac
done

COMMIT="$(git -C "$REPO_ROOT" rev-parse --verify "$REF^{commit}")"
if [[ -z "$WORK" ]]; then
  WORK="$(mktemp -d "${TMPDIR:-/tmp}/sw.repro.XXXXXX")"
elif [[ -e "$WORK" && -n "$(ls -A "$WORK" 2>/dev/null)" ]]; then
  echo "check_reproducible_build.sh: --work 必須是不存在或空的目錄：$WORK" >&2
  exit 2
fi
mkdir -p "$WORK"

declare -A SRC_DIR=( [a]="$WORK/a/checkout-one" [b]="$WORK/b/deeper/nested/checkout-two" )
for side in a b; do
  mkdir -p "$(dirname "${SRC_DIR[$side]}")"
  git clone --quiet --no-checkout "$REPO_ROOT" "${SRC_DIR[$side]}"
  git -C "${SRC_DIR[$side]}" checkout --quiet --detach "$COMMIT"
  echo "== 建置 $side：${SRC_DIR[$side]}（commit ${COMMIT:0:12}）"
  CARGO_TARGET_DIR="$WORK/$side/target" \
    "${SRC_DIR[$side]}/scripts/rust/mkbundle.sh" --release-bundle --stage 2 --profile release \
      --out "$WORK/$side/bundle" --symbols-out "$WORK/$side/symbols"
done

list_files() { ( cd "$1" && find . -type f | LC_ALL=C sort ); }
compare_dirs() { # <目錄 A> <目錄 B>：檔案清單相同，且每個檔案逐位元組相同（cmp）；差異寫到 stdout
  local a=$1 b=$2 f status=0
  if ! diff <(list_files "$a") <(list_files "$b"); then echo "檔案清單不同"; return 1; fi
  while IFS= read -r f; do
    cmp -s "$a/$f" "$b/$f" || { echo "位元組不同：$f"; status=1; }
  done < <(list_files "$a")
  return "$status"
}
status=0
for part in bundle symbols; do
  if [[ "$part" == bundle ]]; then
    dir_a="$(echo "$WORK"/a/bundle/versions/*/bin)"
    dir_b="$(echo "$WORK"/b/bundle/versions/*/bin)"
  else
    dir_a="$WORK/a/symbols"
    dir_b="$WORK/b/symbols"
  fi
  if compare_dirs "$dir_a" "$dir_b" > "$WORK/diff-$part.txt"; then
    echo "== $part：兩次建置逐位元組相同"
    ( cd "$dir_a" && list_files . | xargs sha256sum )
  else
    echo "== $part：兩次建置不同（差異見 $WORK/diff-$part.txt）" >&2
    cat "$WORK/diff-$part.txt" >&2
    status=1
  fi
done
if [[ "$status" -eq 0 ]]; then
  echo "check_reproducible_build: OK（commit ${COMMIT:0:12}，產物目錄 $WORK）"
fi
exit "$status"
