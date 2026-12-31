#!/usr/bin/env bash
# 把本目錄的 SVG 轉成 PNG（2 倍解析度）。需要 Chrome／Chromium 與 Noto Sans CJK TC 字型。
# 用法：docs/images/src/render.sh [瀏覽器執行檔]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
browser="${1:-google-chrome}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

render() {  # render <來源.svg> <輸出.png>
  local size
  size="$(sed -nE '1s/.* width="([0-9]+)" height="([0-9]+)".*/\1,\2/p' "$here/$1")"
  printf '<!doctype html><meta charset="utf-8"><style>body{margin:0}svg{display:block}</style>' >"$work/page.html"
  cat "$here/$1" >>"$work/page.html"
  "$browser" --headless --disable-gpu --hide-scrollbars --user-data-dir="$work/profile" \
    --force-device-scale-factor=2 --window-size="$size" --screenshot="$root/$2" "file://$work/page.html"
}

render serialwrap-en.svg docs/images/serialwrap-en.png
render serialwrap-tw.svg docs/images/serialwrap-tw.png
render confluence-01.svg for-confluence/01-serialwrap.png
render confluence-02.svg for-confluence/02-serialwrap.png
render confluence-03.svg for-confluence/03-serialwrap.png
