#!/usr/bin/env bash
# v0.5.3 A6 第二段：可重複執行的容器假板 TestPilot 驗證入口。
#
# 用法：
#   scripts/docker/run-testpilot.sh --bundle <目錄> [--suite regression|realhw|rm-topo|all] [--case <id>] [--frontend plugin|standalone|both] [--out <目錄>] [--dry-run] [--keep-image]
#
# --frontend（issue 431）：realhw 案例的執行前端，預設 plugin（行為與輸出不變）；standalone／both 只適用 --suite realhw，
#   both 會在同一個容器內先後以 plugin 與 `python3 -m realhw` 各跑一次 P0＋P1 非破壞性案例並逐案比對。
#
# 隔離保證：
# - 映像、容器、網路名稱一律以全小寫 sw-v053-tp-<run_id>- 開頭，並附帶標籤 sw.v053.tp.run_id=<run_id>；
# - 假板測試容器採 --init、--network none、--pids-limit 2000、--memory 8g，單次容器執行上限 20 分鐘；
# - 不掛載 /dev、/run/user、docker.sock、家目錄；不使用 --privileged 或 --cap-add；
# - 清理只依確切容器／映像名稱、本輪精確標籤（label=sw.v053.tp.run_id=<run_id>）與確切暫存路徑，
#   絕不使用 name= 子字串比對或任何萬用字元刪除。
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
TP_DOCKERFILE="$REPO_ROOT/tools/docker/testpilot.Dockerfile"
RT_DOCKERFILE="$REPO_ROOT/tools/docker/remote_tunnel.Dockerfile"

BUNDLE=""
SUITE="all"
OUT=""
DRY_RUN=0
KEEP_IMAGE=0
FRONTEND="plugin"
CASES=()

usage() {
  cat >&2 <<'EOF'
用法：scripts/docker/run-testpilot.sh --bundle <目錄> [--suite regression|realhw|rm-topo|all] [--case <id>] [--frontend plugin|standalone|both] [--out <目錄>] [--dry-run] [--keep-image]
EOF
}

while (($#)); do
  case "$1" in
    --bundle)
      (($# >= 2)) || { echo "缺少 --bundle 參數值" >&2; usage; exit 2; }
      BUNDLE="$2"; shift 2 ;;
    --suite)
      (($# >= 2)) || { echo "缺少 --suite 參數值" >&2; usage; exit 2; }
      SUITE="$2"; shift 2 ;;
    --case)
      (($# >= 2)) || { echo "缺少 --case 參數值" >&2; usage; exit 2; }
      CASES+=("$2"); shift 2 ;;
    --frontend)
      (($# >= 2)) || { echo "缺少 --frontend 參數值" >&2; usage; exit 2; }
      FRONTEND="$2"; shift 2 ;;
    --out)
      (($# >= 2)) || { echo "缺少 --out 參數值" >&2; usage; exit 2; }
      OUT="$2"; shift 2 ;;
    --dry-run)
      DRY_RUN=1; shift ;;
    --keep-image)
      KEEP_IMAGE=1; shift ;;
    -h|--help)
      usage; exit 0 ;;
    *)
      echo "不支援的參數：$1" >&2; usage; exit 2 ;;
  esac
done

if [[ -z "$BUNDLE" ]]; then
  echo "必須指定 --bundle <目錄>" >&2
  usage
  exit 2
fi

case "$SUITE" in
  regression|realhw|rm-topo|all) ;;
  *)
    echo "不支援的 --suite：$SUITE（僅接受 regression|realhw|rm-topo|all）" >&2
    exit 2 ;;
esac

# 產生唯一隨機尾碼，確保所有映像／容器／網路皆以 sw-v053-tp- 開頭且全小寫（V053-767220f-1）。
RAND_HEX="$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
RUN_ID="$(date -u +%Y%m%dt%H%M%Sz)-${RAND_HEX}"
RUN_LABEL="sw.v053.tp.run_id=${RUN_ID}"
TP_IMAGE="sw-v053-tp-${RUN_ID}-img"
RT_IMAGE="sw-v053-tp-${RUN_ID}-rt-img"
# rm-topo 容器名會加上 -attackerap-rhw<pid>-<16碼tag>；前綴控制在 19 字元內以符合 63 字元 DNS 標籤上限。
RT_CONTAINER_PREFIX="sw-v053-tp-${RAND_HEX}"
RT_NETWORK_PREFIX="sw-v053-tp-${RAND_HEX}"

BUNDLE_ABS="$(python3 -c 'import pathlib,sys; print(pathlib.Path(sys.argv[1]).expanduser().resolve())' "$BUNDLE")"
# 預設輸出落在 repo 工作樹之外，避免弄髒工作樹（V053-767220f-7）。
if [[ -z "$OUT" ]]; then
  OUT="${TMPDIR:-/tmp}/sw-v053-tp-out/run-${RUN_ID}"
fi
OUT_ABS="$(python3 -c 'import pathlib,sys; print(pathlib.Path(sys.argv[1]).expanduser().resolve())' "$OUT")"

# 1. 在碰觸 docker 之前檢查輸出目錄無殘留舊報告／子報告（V053-767220f-3）、核對 C8 bundle 與參數範圍。
PYTHONPATH="$REPO_ROOT" python3 -m scripts.docker.testpilot_report check-out-dir --out "$OUT_ABS"
PYTHONPATH="$REPO_ROOT" python3 -m scripts.docker.testpilot_report verify-bundle --bundle "$BUNDLE_ABS" >/dev/null

VAL_ARGS=(--suite "$SUITE" --frontend "$FRONTEND")
for c in ${CASES[@]+"${CASES[@]}"}; do
  VAL_ARGS+=(--case "$c")
done
PLAN_JSON="$(PYTHONPATH="$REPO_ROOT" python3 -m scripts.docker.testpilot_report validate-args "${VAL_ARGS[@]}")"
read -r NEEDS_CONTAINER NEEDS_RM_TOPO < <(python3 -c '
import json, sys
d = json.loads(sys.argv[1])
print("1" if d["needs_container"] else "0", "1" if d["needs_rm_topo"] else "0")
' "$PLAN_JSON")

SHARDS=()
while IFS= read -r s; do
  [[ -n "$s" ]] && SHARDS+=("$s")
done < <(python3 -c '
import json, sys
for sh in json.loads(sys.argv[1]).get("shards") or []:
    print(sh["name"])
' "$PLAN_JSON")

FRONTEND_AGG_ARGS=()
if [[ "$FRONTEND" != "plugin" ]]; then
  FRONTEND_AGG_ARGS=(--frontend "$FRONTEND")
fi

REPO_COMMIT="$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"

build_shard_cmd() {
  local shard="$1"
  local cname="sw-v053-tp-${RUN_ID}-${shard}"
  SHARD_CMD=(
    docker run
    --init
    --name "$cname"
    --label "$RUN_LABEL"
    --network none
    --pids-limit 2000
    --memory 8g
    --mount "type=bind,source=$BUNDLE_ABS,target=/opt/sw-bundle,readonly"
    --mount "type=bind,source=$OUT_ABS,target=/out"
    "$TP_IMAGE"
    --suite "$SUITE"
    --shard "$shard"
    --run-id "$RUN_ID"
  )
  for c in ${CASES[@]+"${CASES[@]}"}; do
    SHARD_CMD+=(--case "$c")
  done
  # 預設 plugin 不帶旗標，保持既有命令列與輸出不變。
  if [[ "$FRONTEND" != "plugin" ]]; then
    SHARD_CMD+=(--frontend "$FRONTEND")
  fi
}

if ((DRY_RUN)); then
  if [[ "$NEEDS_CONTAINER" == "1" ]]; then
    python3 -c 'import shlex, sys; print("+ " + shlex.join(sys.argv[1:]))' \
      docker build --progress=plain -f "$TP_DOCKERFILE" -t "$TP_IMAGE" "$REPO_ROOT"
    for shard in ${SHARDS[@]+"${SHARDS[@]}"}; do
      build_shard_cmd "$shard"
      python3 -c 'import shlex, sys; print("+ " + shlex.join(sys.argv[1:]))' "${SHARD_CMD[@]}"
    done
  fi
  if [[ "$NEEDS_RM_TOPO" == "1" ]]; then
    python3 -c 'import shlex, sys; print("+ " + shlex.join(sys.argv[1:]))' \
      docker build --progress=plain -f "$RT_DOCKERFILE" -t "$RT_IMAGE" "$REPO_ROOT"
    python3 -c 'import shlex, sys; print("+ " + shlex.join(sys.argv[1:]))' \
      python3 -m scripts.docker.run_rm_topo \
      --bundle "$BUNDLE_ABS" --out "$OUT_ABS" \
      --image-tag "$RT_IMAGE" \
      --container-prefix "$RT_CONTAINER_PREFIX" \
      --network-prefix "$RT_NETWORK_PREFIX" \
      --run-id "$RUN_ID"
  fi
  python3 -c 'import shlex, sys; print("+ " + shlex.join(sys.argv[1:]))' \
    python3 -m scripts.docker.testpilot_report aggregate \
    --bundle "$BUNDLE_ABS" --suite "$SUITE" --out "$OUT_ABS" \
    --run-id "$RUN_ID" --repo-commit "$REPO_COMMIT" \
    ${FRONTEND_AGG_ARGS[@]+"${FRONTEND_AGG_ARGS[@]}"}
  exit 0
fi

# 檢查本機 docker 可用性
if ! command -v docker >/dev/null 2>&1 || ! docker info >/dev/null 2>&1; then
  echo "本機 docker 不可用，無法啟動容器假板" >&2
  exit 3
fi

# 輸出目錄只給最小必要權限（V053-767220f-7、V053-3d2ea9a-2）：
#   - 新建的目錄一律從 0700 建立，不受呼叫者 umask 影響；要加 ACL 時先清掉從父目錄繼承的 ACL，否則新增一筆會讓被遮住的
#     繼承項目重新生效；既有目錄的權限不改動；
#   - 只有會把輸出目錄掛成容器的 /out（NEEDS_CONTAINER=1）時，容器內的 swtest（UID 1000）才需要寫入權：
#     本機 UID 1000 免處理；其他 UID 只對 UID 1000 加一筆 ACL（u:1000:rwx），不開放給其他人，
#     沒有 setfacl 或失敗就明確結束（exit 3）；
#   - 純 rm-topo 的 log 與子報告由主機端寫入，沒有容器寫 /out，不要求 ACL。
OUT_IS_NEW=0
if [[ ! -d "$OUT_ABS" ]]; then
  mkdir -p -m 0700 "$OUT_ABS"
  OUT_IS_NEW=1
fi
grant_container_out() {
  command -v setfacl >/dev/null 2>&1 || return 1
  if [[ "$OUT_IS_NEW" == "1" ]]; then
    setfacl -b -k "$OUT_ABS" 2>/dev/null && chmod 0700 "$OUT_ABS" || return 1
  fi
  setfacl -m u:1000:rwx "$OUT_ABS" 2>/dev/null
}
if [[ "$NEEDS_CONTAINER" == "1" && "$(id -u)" != "1000" ]]; then
  if ! grant_container_out; then
    echo "無法讓容器內 UID 1000 寫入輸出目錄 $OUT_ABS：請改以 UID 1000 執行，或安裝 setfacl 並使用支援 ACL 的檔案系統" >&2
    exit 3
  fi
fi

CREATED_CONTAINERS=()
CREATED_IMAGES=()

cleanup() {
  local rc=$?
  for cname in ${CREATED_CONTAINERS[@]+"${CREATED_CONTAINERS[@]}"}; do
    docker rm -f "$cname" >/dev/null 2>&1 || true
  done
  # 只依本輪精確標籤清理任何附帶容器與網路，絕不使用 name= 子字串比對（V053-767220f-5）。
  local labeled_c=() labeled_n=() id
  while IFS= read -r id; do
    [[ -n "$id" ]] && labeled_c+=("$id")
  done < <(docker ps -aq --filter "label=${RUN_LABEL}" 2>/dev/null || true)
  if ((${#labeled_c[@]} > 0)); then
    docker rm -f "${labeled_c[@]}" >/dev/null 2>&1 || true
  fi
  while IFS= read -r id; do
    [[ -n "$id" ]] && labeled_n+=("$id")
  done < <(docker network ls -q --filter "label=${RUN_LABEL}" 2>/dev/null || true)
  if ((${#labeled_n[@]} > 0)); then
    docker network rm "${labeled_n[@]}" >/dev/null 2>&1 || true
  fi
  if ((KEEP_IMAGE == 0)); then
    for img in ${CREATED_IMAGES[@]+"${CREATED_IMAGES[@]}"}; do
      docker image rm -f "$img" >/dev/null 2>&1 || true
    done
  fi
  exit "$rc"
}
trap cleanup EXIT INT TERM

START_EPOCH="$(python3 -c 'import time; print(f"{time.monotonic():.3f}")')"
REPORT_INPUTS=()
STEP_ARGS=()
SUB_RC=0

if [[ "$NEEDS_CONTAINER" == "1" ]]; then
  echo "[run-testpilot] 建置假板驗證映像：$TP_IMAGE"
  BUILD_RC=0
  if DOCKER_BUILDKIT=1 docker build --progress=plain -f "$TP_DOCKERFILE" -t "$TP_IMAGE" "$REPO_ROOT"; then
    CREATED_IMAGES+=("$TP_IMAGE")
  else
    BUILD_RC=$?
    SUB_RC=1
  fi
  STEP_ARGS+=(--step "build-testpilot=${BUILD_RC}")

  if ((BUILD_RC == 0)); then
    for shard in ${SHARDS[@]+"${SHARDS[@]}"}; do
      cname="sw-v053-tp-${RUN_ID}-${shard}"
      build_shard_cmd "$shard"
      CREATED_CONTAINERS+=("$cname")
      echo "[run-testpilot] 啟動隔離容器（分片 ${shard}）：${cname}（--init, --network none, --pids-limit 2000, --memory 8g）"
      SHARD_RC=0
      # 單次容器啟動不超過 20 分鐘（1200s）；逾時後立即停止該容器並記錄結束碼（避免 if ! 反相遺失 $?，V053-dab4b0c-1）。
      if timeout -k 30 1200 "${SHARD_CMD[@]}"; then
        SHARD_RC=0
      else
        SHARD_RC=$?
        SUB_RC=1
      fi
      docker rm -f "$cname" >/dev/null 2>&1 || true
      STEP_ARGS+=(--step "container-${shard}=${SHARD_RC}")
      REPORT_INPUTS+=(--input "$OUT_ABS/container-results-${shard}.json")
    done
  fi
fi

if [[ "$NEEDS_RM_TOPO" == "1" ]]; then
  echo "[run-testpilot] 建置 rm-topo 映像：$RT_IMAGE"
  RT_BUILD_RC=0
  if DOCKER_BUILDKIT=1 docker build --progress=plain -f "$RT_DOCKERFILE" -t "$RT_IMAGE" "$REPO_ROOT"; then
    CREATED_IMAGES+=("$RT_IMAGE")
  else
    RT_BUILD_RC=$?
    SUB_RC=1
  fi
  STEP_ARGS+=(--step "build-rm-topo=${RT_BUILD_RC}")

  if ((RT_BUILD_RC == 0)); then
    RM_ARGS=(
      --bundle "$BUNDLE_ABS"
      --out "$OUT_ABS"
      --image-tag "$RT_IMAGE"
      --container-prefix "$RT_CONTAINER_PREFIX"
      --network-prefix "$RT_NETWORK_PREFIX"
      --run-id "$RUN_ID"
    )
    for c in ${CASES[@]+"${CASES[@]}"}; do
      if [[ "$c" == rm-topo-* ]]; then
        RM_ARGS+=(--case "$c")
      fi
    done
    if PYTHONPATH="$REPO_ROOT" python3 -m scripts.docker.run_rm_topo "${RM_ARGS[@]}"; then
      RM_RC=0
    else
      RM_RC=$?
      SUB_RC=1
    fi
    STEP_ARGS+=(--step "rm-topo=${RM_RC}")
    REPORT_INPUTS+=(--input "$OUT_ABS/rm-topo-results.json")
  fi
fi

ELAPSED="$(python3 -c 'import sys, time; print(f"{max(0.0, time.monotonic() - float(sys.argv[1])):.2f}")' "$START_EPOCH")"
AGG_ARGS=(
  --bundle "$BUNDLE_ABS"
  --suite "$SUITE"
  --out "$OUT_ABS"
  --elapsed "$ELAPSED"
  --run-id "$RUN_ID"
  --repo-commit "$REPO_COMMIT"
)
for c in ${CASES[@]+"${CASES[@]}"}; do
  AGG_ARGS+=(--case "$c")
done
AGG_ARGS+=(${FRONTEND_AGG_ARGS[@]+"${FRONTEND_AGG_ARGS[@]}"})
AGG_ARGS+=(${STEP_ARGS[@]+"${STEP_ARGS[@]}"})
AGG_ARGS+=(${REPORT_INPUTS[@]+"${REPORT_INPUTS[@]}"})

if PYTHONPATH="$REPO_ROOT" python3 -m scripts.docker.testpilot_report aggregate "${AGG_ARGS[@]}"; then
  AGG_RC=0
else
  AGG_RC=$?
fi

echo "[run-testpilot] JSON 報告：$OUT_ABS/testpilot-report.json"
echo "[run-testpilot] Markdown 報告：$OUT_ABS/testpilot-report.md"

if ((AGG_RC != 0 || SUB_RC != 0)); then
  exit 1
fi
exit 0
