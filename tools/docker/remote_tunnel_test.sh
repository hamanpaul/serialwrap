#!/usr/bin/env bash
# serialwrap remote 隧道 docker 四拓樸驗收（設計 spec §11.2；agent_pull 為後補，#見 CLAUDE.md 任務）。
#
# 以真 sshd + 真 `serialwrap remote`（外包系統 ssh）跑四種拓樸，全過才算通過：
#   拓樸 1 direct        uart + agent 同網段（uart 端 -R expose）
#   拓樸 2 NAT→host      uart（NAT）+ relay 同網段，agent CLI colocate 在 relay（uart 端 -R expose）
#   拓樸 3 NAT←client    net_a=uart+relay、net_b=agent+relay，雙 NAT，僅能經 relay（uart -R + agent -L）
#   拓樸 4 agent_pull    uart + agent 同網段，方向反轉：agent 端主動 -L 拉 uart 的 serialwrapd.sock，
#                        uart 端不需 -R、不需第三方 relay（sshd 改跑在 uart 容器上）
# 另跑一組額外驗收（GatewayPorts yes fail-closed）覆蓋斷言⑦。
#
# 每個拓樸驗證（缺一不可，對照 spec §11.2 / task-12-brief；拓樸4 沿用同一組①-⑤，無 NAT/relay 故不適用⑥⑦⑧）：
#   ① 預設不啟用：remote status 空、無 state 檔、無 ssh/autossh 行程、--endpoint 連線失敗（SOCKET_ERROR）
#   ② 手動啟動後：agent 端 session list 有 READY、cmd submit→cmd status 得 done 且輸出正確
#   ③ serialwrapd 不重啟：daemon pid 全程不變
#   ④ close all 後乾淨復歸（同①的檢查方式）
#   ⑤ loopback 不變量：ss -ltn 綁 127.0.0.1；獨立 attacker 容器連不到
#   ⑥ trust boundary：relay 第二個本機使用者 tcp 模式可連（記錄殘留風險）、--remote-socket 模式被拒
#   ⑦ GatewayPorts yes → -R tcp 回 REMOTE_BIND_UNVERIFIED 且無殘留；--remote-socket 仍成功
#   ⑧ -L 對無對應 -R 的 relay 回 starting（非 active）
#
# docker 不可用時：印原因、exit 0（SKIP，不靜默略過）。任何斷言失敗：exit 1。
set -uo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
IMAGE_TAG="${IMAGE_TAG:-serialwrap:remote-tunnel-test}"
DOCKERFILE="${DOCKERFILE:-}"
SKIP_BUILD="${SKIP_BUILD:-0}"
CONTAINER_PREFIX="${CONTAINER_PREFIX:-sw-rt}"
NETWORK_PREFIX="${NETWORK_PREFIX:-net}"
DOCKER_PIDS_LIMIT="${DOCKER_PIDS_LIMIT:-}"
DOCKER_MEMORY_LIMIT="${DOCKER_MEMORY_LIMIT:-}"
DOCKER_LABEL="${DOCKER_LABEL:-}"
SUFFIX="${SUFFIX:-$$}"
DOCKER_LIMIT_ARGS=()
[[ -n "$DOCKER_PIDS_LIMIT" ]] && DOCKER_LIMIT_ARGS+=(--pids-limit "$DOCKER_PIDS_LIMIT")
[[ -n "$DOCKER_MEMORY_LIMIT" ]] && DOCKER_LIMIT_ARGS+=(--memory "$DOCKER_MEMORY_LIMIT")
DOCKER_LABEL_ARGS=()
[[ -n "$DOCKER_LABEL" ]] && DOCKER_LABEL_ARGS=(--label "$DOCKER_LABEL")

log() { echo "[serialwrap] $*"; }
fail() { echo "[serialwrap] FAIL: $*" >&2; exit 1; }

# ── docker 可用性檢查（不可用 → SKIP，非靜默略過）──
if ! command -v docker >/dev/null 2>&1; then
  log "SKIP：找不到 docker 指令，略過 remote-tunnel 三拓樸驗收"
  exit 0
fi
if ! docker info >/dev/null 2>&1; then
  log "SKIP：docker daemon 不可連（docker info 失敗），略過 remote-tunnel 三拓樸驗收"
  exit 0
fi

CLI_PATH=serialwrap
CLI_BUNDLE_MOUNT=()
if [[ -n "${SERIALWRAP_CLI_BUNDLE_DIR:-}" ]]; then
  [[ -d "$SERIALWRAP_CLI_BUNDLE_DIR" ]] || fail "找不到 SERIALWRAP_CLI_BUNDLE_DIR：$SERIALWRAP_CLI_BUNDLE_DIR"
  CLI_BUNDLE_SOURCE=$(cd -- "$SERIALWRAP_CLI_BUNDLE_DIR" && pwd)
  CLI_PATH=/opt/sw-bundle/bin/serialwrap
  CLI_BUNDLE_MOUNT=(--mount "type=bind,source=$CLI_BUNDLE_SOURCE,target=/opt/sw-bundle,readonly")
fi

# SERIALWRAP_BUNDLE_DAEMON=1（realhw 的 rm-topo 案例使用）：uart 容器的 daemon 也換成同一個安裝包的執行檔，並在
# 第一個拓樸斷言之前核對容器裡真正在跑的就是宣告的實作（C7／C10：未宣告預設 rust；Stage 3 A 側宣告 python）。
# 沒設時 daemon 照舊用映像內建的那一支。
UART_DAEMON_ENV=()
BUNDLE_DAEMON="" BUNDLE_DAEMON_VERSION="" BUNDLE_DAEMON_FINGERPRINT="" BUNDLE_EXPECTED_IMPL=""
if [[ "${SERIALWRAP_BUNDLE_DAEMON:-}" == "1" ]]; then
  [[ ${#CLI_BUNDLE_MOUNT[@]} -gt 0 ]] || fail "SERIALWRAP_BUNDLE_DAEMON=1 需要同時設定 SERIALWRAP_CLI_BUNDLE_DIR"
  BUNDLE_EXPECTED_IMPL="${SERIALWRAP_EXPECTED_IMPLEMENTATION:-rust}"
  case "$BUNDLE_EXPECTED_IMPL" in
    rust|python) : ;;
    *) fail "候選核對：宣告的 daemon 實作無效：$BUNDLE_EXPECTED_IMPL" ;;
  esac
  read -r BUNDLE_DAEMON BUNDLE_DAEMON_VERSION BUNDLE_DAEMON_FINGERPRINT < <(python3 -c '
import json, sys
expected = sys.argv[2]
daemon = json.load(open(sys.argv[1], encoding="utf-8"))["components"]["daemon"]
impl = daemon.get("implementation")
if impl != expected:
    sys.stderr.write(f"manifest implementation={impl!r} != expected {expected!r}\n")
    sys.exit(2)
launcher = daemon["launcher"]
fp = daemon.get("code_fingerprint") or (launcher["sha256"][:12] if expected == "rust" else "-")
print("/opt/sw-bundle/" + launcher["path"], daemon["version"], fp)
' "$CLI_BUNDLE_SOURCE/release-manifest.json" "$BUNDLE_EXPECTED_IMPL") || fail "候選核對：安裝包的 release-manifest.json 讀不到、格式不符或與宣告實作（$BUNDLE_EXPECTED_IMPL）不一致"
  UART_DAEMON_ENV=(-e "SERIALWRAP_DAEMON_EXE=$BUNDLE_DAEMON" -e "SERIALWRAP_CLI_EXE=$CLI_PATH")
fi

CONTAINERS=()
NETWORKS=()

cleanup() {
  local rc=$?
  log "cleanup（containers=${#CONTAINERS[@]}, networks=${#NETWORKS[@]}）..."
  for c in ${CONTAINERS[@]+"${CONTAINERS[@]}"}; do
    docker rm -f "$c" >/dev/null 2>&1 || true
  done
  for n in ${NETWORKS[@]+"${NETWORKS[@]}"}; do
    docker network rm "$n" >/dev/null 2>&1 || true
  done
  exit "$rc"
}
trap cleanup EXIT

# ── JSON 取值（host 端 python3；避免每次 parse 都 docker run，加速）──
jpath() {  # jpath <json> <dotted.path> -> 值（純量／true／false／空字串）
  python3 -c '
import json, sys
path = sys.argv[2].split(".") if sys.argv[2] else []
cur = json.loads(sys.argv[1])
for part in path:
    if isinstance(cur, list):
        try:
            cur = cur[int(part)]
        except (ValueError, IndexError):
            cur = None
    elif isinstance(cur, dict):
        cur = cur.get(part)
    else:
        cur = None
    if cur is None:
        break
if cur is None:
    print("")
elif isinstance(cur, bool):
    print("true" if cur else "false")
else:
    print(cur)
' "$1" "$2"
}

tunnels_count() {  # tunnels_count <remote-status-json>
  python3 -c 'import json,sys; print(len(json.loads(sys.argv[1]).get("tunnels",[])))' "$1"
}

session_ready() {  # session_ready <session-list-json> <com>
  python3 -c '
import json, sys
obj = json.loads(sys.argv[1])
com = sys.argv[2]
ok = any(s.get("com") == com and s.get("state") == "READY" for s in obj.get("sessions", []))
print("true" if ok else "false")
' "$1" "$2"
}

# ── 基本斷言 helper ──
assert_ok_true() { [[ "$(jpath "$1" ok)" == "true" ]] || fail "$2：預期 ok:true，實得：$1"; }
assert_ok_false() { [[ "$(jpath "$1" ok)" == "false" ]] || fail "$2：預期 ok:false，實得：$1"; }
assert_field_eq() {  # assert_field_eq <json> <field> <expected> <desc>
  local got; got=$(jpath "$1" "$2")
  [[ "$got" == "$3" ]] || fail "$4：欄位 $2 預期 '$3'，實得 '$got'（完整：$1）"
}

# ── docker 資源 helper ──
mk_net() {
  docker network rm "$1" >/dev/null 2>&1 || true
  docker network create ${DOCKER_LABEL_ARGS[@]+"${DOCKER_LABEL_ARGS[@]}"} "$1" >/dev/null
  NETWORKS+=("$1")
}

start_plain() {  # start_plain <name> <network>
  docker rm -f "$1" >/dev/null 2>&1 || true
  docker run -d --init --name "$1" --network "$2" \
    ${DOCKER_LABEL_ARGS[@]+"${DOCKER_LABEL_ARGS[@]}"} \
    ${DOCKER_LIMIT_ARGS[@]+"${DOCKER_LIMIT_ARGS[@]}"} \
    ${CLI_BUNDLE_MOUNT[@]+"${CLI_BUNDLE_MOUNT[@]}"} "${IMAGE_TAG}" sleep infinity >/dev/null
  CONTAINERS+=("$1")
}

start_uart() {  # start_uart <name> <network> — 容器主行程即 uart_harness.py（fake target + serialwrapd）
  docker rm -f "$1" >/dev/null 2>&1 || true
  docker run -d --init --name "$1" --network "$2" -u tester \
    ${DOCKER_LABEL_ARGS[@]+"${DOCKER_LABEL_ARGS[@]}"} \
    ${DOCKER_LIMIT_ARGS[@]+"${DOCKER_LIMIT_ARGS[@]}"} \
    ${CLI_BUNDLE_MOUNT[@]+"${CLI_BUNDLE_MOUNT[@]}"} \
    ${UART_DAEMON_ENV[@]+"${UART_DAEMON_ENV[@]}"} "${IMAGE_TAG}" \
    python3 /opt/serialwrap/tools/docker/uart_harness.py >/dev/null
  CONTAINERS+=("$1")
}

sshd_up() {  # sshd_up <container> [config]
  local c=$1 cfg=${2:-/etc/ssh/sshd_config}
  docker exec "$c" bash -c "mkdir -p /run/sshd && /usr/sbin/sshd -f ${cfg}" >/dev/null
}

start_role() {  # start_role <name> <network> [gwyes] — sshd host（agent/relay）
  local name=$1 net=$2 variant=${3:-normal}
  start_plain "$name" "$net"
  local cfg=/etc/ssh/sshd_config
  [[ "$variant" == "gwyes" ]] && cfg=/etc/ssh/sshd_config.gwyes
  sshd_up "$name" "$cfg"
}

wait_uart_ready() {  # wait_uart_ready <container> [timeout_s]
  local c=$1 timeout=${2:-30} waited=0
  while (( waited < timeout )); do
    if docker exec -u tester "$c" test -f /home/tester/sw-uart.env 2>/dev/null; then
      assert_bundle_daemon "$c"
      return 0
    fi
    sleep 1; waited=$((waited + 1))
  done
  log "uart harness 逾時未就緒，$c 的 stdout："
  docker logs "$c" || true
  fail "$c：uart harness（fake target + serialwrapd）逾時未就緒"
}

teardown_now() {  # teardown_now c1 c2 ... -- net1 net2 ...（立即回收，trap 仍作最後防線）
  local containers=() networks=() seen_dash=0
  for a in "$@"; do
    if [[ "$a" == "--" ]]; then seen_dash=1; continue; fi
    if [[ "$seen_dash" == "0" ]]; then containers+=("$a"); else networks+=("$a"); fi
  done
  for c in ${containers[@]+"${containers[@]}"}; do docker rm -f "$c" >/dev/null 2>&1 || true; done
  for n in ${networks[@]+"${networks[@]}"}; do docker network rm "$n" >/dev/null 2>&1 || true; done
}

# ── uart 端（expose／-R）呼叫封裝：daemon harness 的 RUN_DIR 是動態 tempdir，
#    每次呼叫先讀 harness 寫出的 env 檔，轉成 `docker exec -e K=V` 陣列注入 ──
UART_ENV_ARGS=()
uart_load_env() {
  local c=$1 content
  content=$(docker exec -u tester "$c" cat /home/tester/sw-uart.env 2>/dev/null) \
    || fail "$c：讀不到 sw-uart.env（harness 未就緒？）"
  UART_ENV_ARGS=()
  local line
  while IFS= read -r line; do
    [[ "$line" =~ ^export\ ([A-Za-z_][A-Za-z0-9_]*)=(.*)$ ]] || continue
    UART_ENV_ARGS+=("-e" "${BASH_REMATCH[1]}=${BASH_REMATCH[2]}")
  done <<< "$content"
  [[ ${#UART_ENV_ARGS[@]} -gt 0 ]] || fail "$c：sw-uart.env 內容為空或解析失敗：$content"
}
uart_exec() {  # uart_exec <container> <serialwrap-subcmd...>
  local c=$1; shift
  uart_load_env "$c"
  docker exec -u tester "${UART_ENV_ARGS[@]}" "$c" "$CLI_PATH" "$@"
}
uart_open() { local c=$1; shift; uart_exec "$c" remote "$@"; }
uart_close_all() { uart_exec "$1" remote close all; }
uart_status() { uart_exec "$1" remote status; }
uart_daemon_pid() { jpath "$(uart_exec "$1" daemon status)" pid; }
assert_bundle_daemon() {  # assert_bundle_daemon <container> — 沒設 SERIALWRAP_BUNDLE_DAEMON 時不核對
  [[ -n "$BUNDLE_DAEMON" ]] || return 0
  local c=$1 st pid image sha cmdline_b64 verdict_out
  st=$(uart_exec "$c" daemon status)
  pid=$(jpath "$st" pid)
  [[ "$pid" =~ ^[0-9]+$ ]] || fail "候選核對：$c 取不到 daemon pid：$st"
  assert_field_eq "$st" version "$BUNDLE_DAEMON_VERSION" "候選核對：$c 的 daemon 版本"
  if [[ "$BUNDLE_DAEMON_FINGERPRINT" != "-" ]]; then
    assert_field_eq "$st" code_fingerprint "$BUNDLE_DAEMON_FINGERPRINT" "候選核對：$c 的 daemon 程式碼指紋"
  fi
  image=$(docker exec -u tester "$c" readlink "/proc/$pid/exe") || image=""
  sha=$(docker exec -u tester "$c" sha256sum "/proc/$pid/exe" | cut -d' ' -f1) || sha=""
  cmdline_b64=""
  if [[ "$BUNDLE_EXPECTED_IMPL" != "rust" ]]; then
    cmdline_b64=$(docker exec -u tester "$c" base64 -w0 "/proc/$pid/cmdline" 2>/dev/null) || cmdline_b64=""
  fi
  verdict_out=$(python3 -c '
import base64, hashlib, json, os, sys
repo_root, bundle_root, expected, image, sha, cmdline_b64, pid_str, cli_path, ver, fp = sys.argv[1:11]
sys.path.insert(0, repo_root)
from tools.stage3.daemon_identity import classify
from tools.stage3 import python_launcher

def map_path(p: str) -> str:
    if p == "/opt/sw-bundle":
        return bundle_root
    if p.startswith("/opt/sw-bundle/"):
        return bundle_root + p[len("/opt/sw-bundle"):]
    return p

def file_sha256(p: str) -> str | None:
    try:
        h = hashlib.sha256()
        with open(p, "rb") as fh:
            for chunk in iter(lambda: fh.read(1024 * 1024), b""):
                h.update(chunk)
        return h.hexdigest()
    except OSError:
        return None

manifest = json.load(open(os.path.join(bundle_root, "release-manifest.json"), encoding="utf-8"))
mapped_image = os.path.realpath(map_path(image)) if image else None
real_root = os.path.realpath(bundle_root)
in_install = False
if mapped_image:
    try:
        in_install = mapped_image != real_root and os.path.commonpath([mapped_image, real_root]) == real_root
    except ValueError:
        in_install = False
argv = None
if cmdline_b64:
    try:
        raw = base64.b64decode(cmdline_b64)
        parts = [part.decode("utf-8", errors="surrogateescape") for part in raw.rstrip(b"\x00").split(b"\x00") if part]
        argv = [map_path(item) for item in parts]
    except Exception:
        argv = None
measurement = {
    "pid": int(pid_str),
    "image_path": mapped_image,
    "image_sha256": sha or None,
    "argv": argv,
    "in_install": in_install,
    "error": None if mapped_image else "readlink_failed",
}
impl, reason = classify(measurement, manifest, bundle_root)
if impl != expected:
    got = impl or "unknown"
    why = reason or "mismatch"
    sys.stderr.write(f"expected={expected} got={got} reason={why}\n")
    sys.exit(1)

mapped_cli = os.path.realpath(map_path(cli_path))
cli_sha = file_sha256(mapped_cli)
declared_cli_sha = (manifest.get("components") or {}).get("cli", {}).get("sha256")
if not cli_sha or (declared_cli_sha and cli_sha != declared_cli_sha):
    sys.stderr.write(f"cli_sha_mismatch expected={declared_cli_sha} got={cli_sha}\n")
    sys.exit(1)

out = {
    "implementation": impl,
    "version": ver,
    "code_fingerprint": fp,
    "image_sha256": sha,
    "cli_sha256": cli_sha,
}
declared_rt = ((manifest.get("components") or {}).get("daemon") or {}).get("runtime")
if impl == "python" and isinstance(declared_rt, dict) and declared_rt.get("sha256") == python_launcher.LAUNCHER_SHA256:
    mapped_rt = os.path.realpath(argv[0]) if argv else ""
    rt_sha = file_sha256(mapped_rt) if mapped_rt else None
    if not rt_sha or rt_sha != python_launcher.LAUNCHER_SHA256:
        sys.stderr.write(f"runtime_launcher_sha_mismatch expected={python_launcher.LAUNCHER_SHA256} got={rt_sha}\n")
        sys.exit(1)
    out["runtime_sha256"] = rt_sha
print(json.dumps(out, ensure_ascii=False, sort_keys=True))
' "$ROOT_DIR" "$CLI_BUNDLE_SOURCE" "$BUNDLE_EXPECTED_IMPL" "$image" "$sha" "$cmdline_b64" "$pid" "$CLI_PATH" "$(jpath "$st" version)" "$(jpath "$st" code_fingerprint)" 2>&1) \
    || fail "候選核對：$c 容器內執行中的 daemon 與宣告實作（$BUNDLE_EXPECTED_IMPL）不符：$verdict_out（image='$image'）"
  log "  候選核對 PASS：$c 執行 $BUNDLE_EXPECTED_IMPL $BUNDLE_DAEMON_VERSION（指紋 $BUNDLE_DAEMON_FINGERPRINT）"
  log "  候選核對量測：${verdict_out}"
  assert_bundle_profiles "$c" "$pid"
}
# V053-5d631ff-2：每個拓樸各自量測「候選出貨 profiles 樹摘要」與「daemon 實際使用的測試 profile」。
# 實際使用的目錄取自該 daemon 的 /proc/<pid>/cmdline（--profile-dir），不是從別處推測；量不到就 fail。
assert_bundle_profiles() {  # assert_bundle_profiles <container> <daemon_pid>
  local c=$1 pid=$2 prof_cmdline_b64 prof_dir listing prof_out
  prof_cmdline_b64=$(docker exec -u tester "$c" base64 -w0 "/proc/$pid/cmdline" 2>/dev/null) || prof_cmdline_b64=""
  prof_dir=$(python3 -c '
import base64, sys
raw = base64.b64decode(sys.argv[1]) if sys.argv[1] else b""
parts = [p.decode("utf-8", "surrogateescape") for p in raw.split(b"\x00") if p]
for i, part in enumerate(parts):
    if part == "--profile-dir" and i + 1 < len(parts):
        print(parts[i + 1])
        break
    if part.startswith("--profile-dir="):
        print(part.split("=", 1)[1])
        break
' "$prof_cmdline_b64") || prof_dir=""
  [[ -n "$prof_dir" ]] || fail "候選核對：$c 的 daemon 命令列沒有 --profile-dir，無法量測實際生效的 profiles"
  listing=$(docker exec -u tester "$c" sh -c 'cd "$1" && sha256sum -- *' _ "$prof_dir" 2>&1) \
    || fail "候選核對：$c 讀不到 daemon 實際使用的 profile 目錄 $prof_dir：$listing"
  prof_out=$(printf '%s\n' "$listing" \
    | python3 "$ROOT_DIR/scripts/docker/testpilot_report.py" measure-profiles --bundle "$CLI_BUNDLE_SOURCE" 2>&1) \
    || fail "候選核對：$c profiles 量測不成立：$prof_out"
  log "  候選 profiles 量測：${prof_out}"
}
uart_state_files() {
  uart_load_env "$1"
  docker exec -u tester "${UART_ENV_ARGS[@]}" "$1" bash -c 'ls "$SERIALWRAP_RUN_DIR"/remote/*.json 2>/dev/null'
}

# ── 拓樸4／agent_pull 專用：uart 容器上跑 sshd + 推算其 serialwrapd.sock 路徑 ──
uart_sshd_up() {  # uart_sshd_up <container>
  # start_uart 以 `docker run -u tester` 起主行程；docker exec 不帶 -u 會繼承該
  # 預設使用者（非 root），讀不到 0600 的 host key（"no hostkeys available -- exiting"）。
  # 其他拓樸的 sshd_up() 用在 start_plain/start_role（無 -u，預設 root）建的容器上
  # 不受影響，此處對 uart 容器強制 -u root。
  docker exec -u root "$1" bash -c "mkdir -p /run/sshd && /usr/sbin/sshd -f /etc/ssh/sshd_config" \
    || fail "$1：sshd 啟動失敗（拓樸4 agent_pull 需要 uart 端跑 sshd）"
}
uart_socket_path() {  # uart_socket_path <container> — daemon harness 的 socket_path = RUN_DIR/serialwrapd.sock
                      # （func-test/lib/daemon_harness.py 的 self._socket_path = self._root/"run"/"serialwrapd.sock"），
                      # 供拓樸4 --remote-socket 用；RUN_DIR 為 tempfile 動態路徑，須讀 sw-uart.env 取得。
  local c=$1 run_dir
  # 在容器內 source 後再取值，而非自行 sed 取右值：uart_harness.py 是以
  # shlex.quote() 寫出（tools/docker/uart_harness.py:87），sed 會把引號一併帶進路徑，
  # 使 --remote-socket 指向不存在的 socket。目前 tempfile 路徑不含需引號的字元故
  # 看不出差異，但那是會靜默壞掉的脆弱寫法（Copilot review）。
  run_dir=$(docker exec -u tester "$c" bash -c \
    'set -a; . /home/tester/sw-uart.env; printf "%s" "$SERIALWRAP_RUN_DIR"') \
    || fail "$c：讀不到／source 不了 sw-uart.env（harness 未就緒？）"
  [[ -n "$run_dir" ]] || fail "$c：sw-uart.env 缺 SERIALWRAP_RUN_DIR"
  echo "${run_dir}/serialwrapd.sock"
}

# ── connect 端（-L，拓樸 3 dual_nat 與拓樸 4 agent_pull 用）：固定 RUN_DIR，無 daemon，不需動態 env 檔 ──
ROLE_RUN_DIR=/home/tester/.sw-run
role_exec() { local c=$1; shift; docker exec -u tester -e SERIALWRAP_RUN_DIR="${ROLE_RUN_DIR}" "$c" "$CLI_PATH" "$@"; }
role_open() { local c=$1; shift; role_exec "$c" remote "$@"; }
role_close_all() { role_exec "$1" remote close all; }
role_status() { role_exec "$1" remote status; }
role_state_files() {
  docker exec -u tester -e SERIALWRAP_RUN_DIR="${ROLE_RUN_DIR}" "$1" bash -c 'ls "$SERIALWRAP_RUN_DIR"/remote/*.json 2>/dev/null'
}

# ── endpoint 端（agent CLI／attacker）：純 --endpoint，與 remote CLI 的 RUN_DIR 無關 ──
endpoint_exec() {  # endpoint_exec <container> <user> <endpoint> <serialwrap-subcmd...>
  local c=$1 u=$2 ep=$3; shift 3
  docker exec -u "$u" "$c" "$CLI_PATH" --endpoint "$ep" "$@"
}

assert_no_tunnel_process() {  # assert_no_tunnel_process <container> [user]
  local c=$1 u=${2:-tester} out
  out=$(docker exec -u "$u" "$c" bash -c 'pgrep -x ssh; pgrep -x autossh' 2>/dev/null || true)
  [[ -z "$out" ]] || fail "$c：仍有殘留 ssh/autossh 行程（user=$u）：$out"
}

assert_loopback_bind() {  # assert_loopback_bind <container> <port>
  local c=$1 port=$2 line addr
  line=$(docker exec "$c" ss -ltn 2>/dev/null | awk -v p=":${port}\$" '$4 ~ p {print; exit}')
  [[ -n "$line" ]] || fail "assertion⑤：$c port $port 找不到 listener（ss -ltn 無輸出）"
  addr=$(echo "$line" | awk '{print $4}')
  case "$addr" in
    127.0.0.1:*|127.*) : ;;
    *) fail "assertion⑤：$c port $port bind 位址非 loopback：$addr" ;;
  esac
  log "  ss 確認 $c:$port 綁 $addr（loopback-only）"
}

# ── 斷言①／④共用：預設不啟用／teardown 後乾淨復歸 ──
assert_default_off() {  # assert_default_off <uart_c> <endpoint_container> <endpoint> [user]
  local uart_c=$1 epc=$2 ep=$3 user=${4:-root}
  local st n sf out ec
  st=$(uart_status "$uart_c")
  n=$(tunnels_count "$st")
  [[ "$n" == "0" ]] || fail "$uart_c：remote status 非空：$st"
  sf=$(uart_state_files "$uart_c")
  [[ -z "$sf" ]] || fail "$uart_c：發現殘留 state 檔：$sf"
  assert_no_tunnel_process "$uart_c" tester
  out=$(endpoint_exec "$epc" "$user" "$ep" daemon status)
  assert_ok_false "$out" "$epc -> $ep 應不可連"
  ec=$(jpath "$out" error_code)
  [[ "$ec" == "SOCKET_ERROR" ]] || fail "$epc -> $ep：預期 error_code=SOCKET_ERROR，實得 $ec（$out）"
  log "  default-off 確認：$uart_c 無 state／行程；$epc -> $ep 不可連（SOCKET_ERROR）"
}

assert_role_default_off() {  # assert_role_default_off <container>（-L 端自身 state，僅拓樸3用）
  local c=$1 st n sf
  st=$(role_status "$c")
  n=$(tunnels_count "$st")
  [[ "$n" == "0" ]] || fail "$c：remote status 非空：$st"
  sf=$(role_state_files "$c")
  [[ -z "$sf" ]] || fail "$c：發現殘留 state 檔：$sf"
  assert_no_tunnel_process "$c" tester
}

assert_pid_unchanged() {  # assert_pid_unchanged <uart_c> <expected_pid> <desc>
  local got; got=$(uart_daemon_pid "$1")
  [[ "$got" == "$2" ]] || fail "$3：serialwrapd pid 改變了！before=$2 after=$got"
  log "  assertion③（pid-unchanged）PASS：$1 pid=$got（$3）"
}

# ── 斷言②：agent 端 session list READY + cmd submit -> done ──
assert_session_and_cmd() {  # assert_session_and_cmd <endpoint_container> <user> <endpoint>
  local c=$1 u=$2 ep=$3 sl ready submit cmd_id status_json done stdout
  sl=$(endpoint_exec "$c" "$u" "$ep" session list)
  assert_ok_true "$sl" "session list（$c -> $ep）"
  ready=$(session_ready "$sl" "COM0")
  [[ "$ready" == "true" ]] || fail "COM0 未 READY（$c -> $ep）：$sl"

  submit=$(endpoint_exec "$c" "$u" "$ep" cmd submit --selector COM0 --cmd 'uname -a')
  assert_ok_true "$submit" "cmd submit（$c -> $ep）"
  cmd_id=$(jpath "$submit" cmd_id)
  [[ -n "$cmd_id" ]] || fail "cmd submit 未回 cmd_id（$c -> $ep）：$submit"

  status_json="" done=0
  for _ in $(seq 1 30); do
    status_json=$(endpoint_exec "$c" "$u" "$ep" cmd status --cmd-id "$cmd_id")
    if [[ "$(jpath "$status_json" command.status)" == "done" ]]; then done=1; break; fi
    sleep 1
  done
  [[ "$done" == "1" ]] || fail "cmd 逾時未完成（$c -> $ep）：$status_json"
  stdout=$(jpath "$status_json" command.stdout)
  [[ "$stdout" == "RESULT:uname -a:OK" ]] || fail "cmd stdout 不符（$c -> $ep）：得 '$stdout'"
  log "  assertion②（session+cmd）PASS：$c -> $ep（stdout=$stdout）"
}

# ══════════════════════════ 拓樸 1／direct ══════════════════════════
topology_direct() {
  log "=== 拓樸 1／direct：uart + agent 同網段（net_direct）==="
  local net="${NETWORK_PREFIX}_direct_${SUFFIX}"
  local uart="${CONTAINER_PREFIX}-uart1-${SUFFIX}" agent="${CONTAINER_PREFIX}-agent1-${SUFFIX}" attacker="${CONTAINER_PREFIX}-attacker1-${SUFFIX}"
  local ep="tcp://127.0.0.1:7777"

  mk_net "$net"
  start_uart "$uart" "$net"
  start_role "$agent" "$net"
  start_plain "$attacker" "$net"
  wait_uart_ready "$uart"

  assert_default_off "$uart" "$agent" "$ep" root
  local pid_before; pid_before=$(uart_daemon_pid "$uart")

  local open_json; open_json=$(uart_open "$uart" "tester@${agent}:7777")
  assert_ok_true "$open_json" "拓樸1 uart 裸 remote（-R 預設）expose"
  assert_field_eq "$open_json" status active "拓樸1 uart 裸 remote（-R 預設）expose"

  assert_session_and_cmd "$agent" root "$ep"
  assert_pid_unchanged "$uart" "$pid_before" "拓樸1 expose 後"

  # 斷言⑤：loopback 不變量 + 獨立 attacker 容器連不到
  assert_loopback_bind "$agent" 7777
  # BC-24：daemon 子指令屬本機管理，非 loopback endpoint 在連線前即回 REMOTE_NOT_SUPPORTED，驗不到可達性；
  # 改用一般 RPC（session list），由實際連線失敗（SOCKET_ERROR）證明 daemon 只綁 loopback。
  local atk_out; atk_out=$(endpoint_exec "$attacker" root "tcp://${agent}:7777" session list)
  assert_ok_false "$atk_out" "拓樸1 attacker 應無法連 ${agent}:7777"
  [[ "$(jpath "$atk_out" error_code)" == "SOCKET_ERROR" ]] \
    || fail "拓樸1 attacker：預期 error_code=SOCKET_ERROR，實得：$atk_out"
  log "assertion⑤（loopback+attacker 隔離）PASS：拓樸1"

  local closed; closed=$(uart_close_all "$uart")
  assert_ok_true "$closed" "拓樸1 remote close all"
  sleep 1
  assert_default_off "$uart" "$agent" "$ep" root
  assert_pid_unchanged "$uart" "$pid_before" "拓樸1 close 後（assertion④）"

  teardown_now "$uart" "$agent" "$attacker" -- "$net"
  log "=== 拓樸 1／direct：PASS ==="
}

# ══════════════════════════ 拓樸 2／NAT→host ══════════════════════════
topology_nat_host() {
  log "=== 拓樸 2／NAT→host：uart(NAT) + relay 同網段（net_a），agent CLI colocate 在 relay ==="
  local net="${NETWORK_PREFIX}_a_${SUFFIX}"
  local uart="${CONTAINER_PREFIX}-uart2-${SUFFIX}" relay="${CONTAINER_PREFIX}-relay2-${SUFFIX}" attacker="${CONTAINER_PREFIX}-attacker2-${SUFFIX}"
  local ep="tcp://127.0.0.1:7777"
  local sock=/home/tester/.sw-relay/relay-sw.sock

  mk_net "$net"
  start_uart "$uart" "$net"
  start_role "$relay" "$net"
  start_plain "$attacker" "$net"
  wait_uart_ready "$uart"

  assert_default_off "$uart" "$relay" "$ep" root
  local pid_before; pid_before=$(uart_daemon_pid "$uart")

  # --- tcp 模式（-R 預設） ---
  local open_json; open_json=$(uart_open "$uart" -R "tester@${relay}:7777")
  assert_ok_true "$open_json" "拓樸2 tcp -R expose"
  assert_field_eq "$open_json" status active "拓樸2 tcp -R expose"
  assert_session_and_cmd "$relay" root "$ep"
  assert_pid_unchanged "$uart" "$pid_before" "拓樸2 tcp expose 後"
  assert_loopback_bind "$relay" 7777

  # 斷言⑤延伸（R2 review finding：補真攻擊者連線隔離斷言，不只是 ss 位址檢查）——
  # attacker 是與 relay 同網段（net_a）的獨立容器，直連 relay 的「非 loopback」容器位址
  # （tcp://<relay-container>:7777，不是合法 agent 用的 relay 自身 127.0.0.1）應失敗，
  # 證明轉發真的只綁 relay loopback、network 上其他 host 連不進來。
  # BC-24：daemon 子指令屬本機管理，非 loopback endpoint 在連線前即回 REMOTE_NOT_SUPPORTED，驗不到可達性；
  # 改用一般 RPC（session list），由實際連線失敗（SOCKET_ERROR）證明 daemon 只綁 loopback。
  local atk_out; atk_out=$(endpoint_exec "$attacker" root "tcp://${relay}:7777" session list)
  assert_ok_false "$atk_out" "拓樸2 attacker（net_a，非 loopback 位址）應無法連 ${relay}:7777"
  [[ "$(jpath "$atk_out" error_code)" == "SOCKET_ERROR" ]] \
    || fail "拓樸2 attacker（net_a）：預期 error_code=SOCKET_ERROR，實得：$atk_out"
  log "assertion⑤延伸（跨容器攻擊者隔離，tcp 模式）PASS：拓樸2"

  # 斷言⑥ 前半：relay 上第二個本機使用者（otheruser）tcp loopback 模式「可連」（已知殘留風險）
  local other_out; other_out=$(endpoint_exec "$relay" otheruser "$ep" daemon status)
  assert_ok_true "$other_out" "assertion⑥（tcp 殘留風險）otheruser 應可連 ${relay} ${ep}"
  log "assertion⑥a（trust-boundary tcp 殘留風險，符合預期）PASS：otheruser 可連 tcp loopback"

  uart_close_all "$uart" >/dev/null
  sleep 1
  assert_default_off "$uart" "$relay" "$ep" root
  assert_pid_unchanged "$uart" "$pid_before" "拓樸2 tcp close 後"

  # --- --remote-socket 硬化模式 ---
  open_json=$(uart_open "$uart" --remote-socket "$sock" "tester@${relay}:7777")
  assert_ok_true "$open_json" "拓樸2 remote-socket expose"
  assert_field_eq "$open_json" status active "拓樸2 remote-socket expose"

  local sl ready
  sl=$(endpoint_exec "$relay" tester "$sock" session list)
  assert_ok_true "$sl" "拓樸2 remote-socket：tester session list"
  ready=$(session_ready "$sl" "COM0")
  [[ "$ready" == "true" ]] || fail "拓樸2 remote-socket：tester 應可見 COM0 READY：$sl"

  # 斷言⑥ 後半：otheruser 對 --remote-socket endpoint 應被拒（無檔案權限，.sw-relay 目錄 0700）
  local other_json; other_json=$(endpoint_exec "$relay" otheruser "$sock" session list)
  assert_ok_false "$other_json" "assertion⑥（remote-socket 硬化）otheruser 應被拒於 $sock"
  log "assertion⑥b（trust-boundary remote-socket 硬化）PASS：otheruser 被拒，tester 仍可連"

  uart_close_all "$uart" >/dev/null
  sleep 1
  docker exec "$relay" rm -f "$sock" >/dev/null 2>&1 || true
  assert_default_off "$uart" "$relay" "$ep" root
  assert_pid_unchanged "$uart" "$pid_before" "拓樸2 remote-socket close 後（assertion④）"

  teardown_now "$uart" "$relay" "$attacker" -- "$net"
  log "=== 拓樸 2／NAT→host：PASS ==="
}

# ══════════════════════════ 拓樸 3／NAT←client（雙 NAT relay）══════════════════════════
topology_dual_nat() {
  log "=== 拓樸 3／NAT←client：net_a=uart+relay、net_b=agent+relay，uart 與 agent 無共網段 ==="
  local neta="${NETWORK_PREFIX}_a_${SUFFIX}" netb="${NETWORK_PREFIX}_b_${SUFFIX}"
  local uart="${CONTAINER_PREFIX}-uart3-${SUFFIX}" relay="${CONTAINER_PREFIX}-relay3-${SUFFIX}" agent="${CONTAINER_PREFIX}-agent3-${SUFFIX}" attacker="${CONTAINER_PREFIX}-attacker3-${SUFFIX}"
  local ep="tcp://127.0.0.1:7777"
  local sock=/home/tester/.sw-relay/relay-sw.sock

  mk_net "$neta"
  mk_net "$netb"
  start_uart "$uart" "$neta"
  start_plain "$relay" "$neta"
  docker network connect "$netb" "$relay"
  sshd_up "$relay"
  start_plain "$agent" "$netb"
  start_plain "$attacker" "$neta"
  wait_uart_ready "$uart"

  # 確認雙 NAT 隔離：uart 與 agent 互不可達
  local direct_out
  direct_out=$(docker exec "$agent" python3 -c "
import socket
s = socket.socket(); s.settimeout(2)
try:
    s.connect((\"${uart}\", 22))
    print(\"REACHABLE\")
except OSError:
    print(\"unreachable\")
" 2>/dev/null || echo "unreachable")
  [[ "$direct_out" != "REACHABLE" ]] || fail "拓樸3：uart 與 agent 竟然互通（net_a／net_b 未隔離）"

  # 斷言⑧：-L 對「無對應 -R」的 relay 應回 starting（先於 uart 開 -R 之前跑）
  local l_json
  l_json=$(role_open "$agent" -L --ready-timeout 3 "tester@${relay}:7777")
  assert_ok_true "$l_json" "拓樸3 assertion⑧：-L pre-check（無對應 -R）"
  assert_field_eq "$l_json" status starting "assertion⑧：-L 無對應 -R 時應回 starting（非 active）"
  role_close_all "$agent" >/dev/null
  sleep 1
  log "assertion⑧（-L 端到端誠實）PASS：無對應 -R 時回 starting"

  assert_default_off "$uart" "$agent" "$ep" root
  assert_role_default_off "$agent"
  local pid_before; pid_before=$(uart_daemon_pid "$uart")

  # --- tcp 模式端到端：uart -R、agent -L ---
  local r_json; r_json=$(uart_open "$uart" "tester@${relay}:7777")
  assert_ok_true "$r_json" "拓樸3 tcp -R expose"
  assert_field_eq "$r_json" status active "拓樸3 tcp -R expose"

  l_json=$(role_open "$agent" -L "tester@${relay}:7777")
  assert_ok_true "$l_json" "拓樸3 tcp -L connect"
  assert_field_eq "$l_json" status active "拓樸3 tcp -L connect"

  assert_session_and_cmd "$agent" root "$ep"
  assert_pid_unchanged "$uart" "$pid_before" "拓樸3 tcp 端到端後"
  assert_loopback_bind "$relay" 7777

  # 斷言⑤延伸（R2 review finding：雙 NAT 拓樸也補真攻擊者連線隔離斷言）——
  # attacker 與 relay/uart 同 net_a，直連 relay 的「非 loopback」容器位址應失敗。
  # BC-24：daemon 子指令屬本機管理，非 loopback endpoint 在連線前即回 REMOTE_NOT_SUPPORTED，驗不到可達性；
  # 改用一般 RPC（session list），由實際連線失敗（SOCKET_ERROR）證明 daemon 只綁 loopback。
  local atk_out; atk_out=$(endpoint_exec "$attacker" root "tcp://${relay}:7777" session list)
  assert_ok_false "$atk_out" "拓樸3 attacker（net_a，非 loopback 位址）應無法連 ${relay}:7777"
  [[ "$(jpath "$atk_out" error_code)" == "SOCKET_ERROR" ]] \
    || fail "拓樸3 attacker（net_a）：預期 error_code=SOCKET_ERROR，實得：$atk_out"
  # agent 雖是合法一方，但這裡繞過自己的 -L 轉發、改直連 relay 的容器位址（非 relay 自身
  # 127.0.0.1）：relay port 只綁 loopback，即使是 net_b 上「已授權」的 host 這樣連也該失敗，
  # 證明合法路徑必須經過 relay 自身的 127.0.0.1（-L 轉發），而不是網路可達即可連。
  # BC-24：daemon 子指令在連線前即拒絕非 loopback endpoint；以一般 RPC 驗證繞過 -L 的直連確實連不到。
  local agent_direct_out; agent_direct_out=$(endpoint_exec "$agent" root "tcp://${relay}:7777" session list)
  assert_ok_false "$agent_direct_out" "拓樸3 agent（net_b，繞過 -L 直連）應無法連 ${relay}:7777"
  [[ "$(jpath "$agent_direct_out" error_code)" == "SOCKET_ERROR" ]] \
    || fail "拓樸3 agent（net_b 繞過 -L）：預期 error_code=SOCKET_ERROR，實得：$agent_direct_out"
  log "assertion⑤延伸（跨容器攻擊者隔離：net_a attacker + net_b agent 繞過 -L 直連皆失敗）PASS：拓樸3"

  role_close_all "$agent" >/dev/null
  uart_close_all "$uart" >/dev/null
  sleep 1
  assert_default_off "$uart" "$agent" "$ep" root
  assert_role_default_off "$agent"
  assert_pid_unchanged "$uart" "$pid_before" "拓樸3 tcp close 後（assertion④）"

  # --- --remote-socket 硬化模式端到端（R2 finding 1：必須也走得通）---
  r_json=$(uart_open "$uart" --remote-socket "$sock" "tester@${relay}:7777")
  assert_ok_true "$r_json" "拓樸3 remote-socket -R expose"
  assert_field_eq "$r_json" status active "拓樸3 remote-socket -R expose"

  l_json=$(role_open "$agent" -L --remote-socket "$sock" "tester@${relay}:7777")
  assert_ok_true "$l_json" "拓樸3 remote-socket -L connect"
  assert_field_eq "$l_json" status active "拓樸3 remote-socket -L connect"

  assert_session_and_cmd "$agent" root "$ep"
  assert_pid_unchanged "$uart" "$pid_before" "拓樸3 remote-socket 端到端後"

  role_close_all "$agent" >/dev/null
  uart_close_all "$uart" >/dev/null
  sleep 1
  docker exec "$relay" rm -f "$sock" >/dev/null 2>&1 || true
  assert_default_off "$uart" "$agent" "$ep" root
  assert_role_default_off "$agent"
  assert_pid_unchanged "$uart" "$pid_before" "拓樸3 remote-socket close 後（assertion④）"

  teardown_now "$uart" "$relay" "$agent" "$attacker" -- "$neta" "$netb"
  log "=== 拓樸 3／NAT←client：PASS ==="
}

# ══════════════════════════ 拓樸 4／agent_pull（方向反轉：agent -L 拉 uart）══════════════════════════
topology_agent_pull() {
  log "=== 拓樸 4／agent_pull：uart + agent 同網段，agent 端主動 -L 拉 uart 的 serialwrapd.sock（無 -R、無 relay）==="
  local net="${NETWORK_PREFIX}_agent_pull_${SUFFIX}"
  local uart="${CONTAINER_PREFIX}-uartap-${SUFFIX}" agent="${CONTAINER_PREFIX}-agentap-${SUFFIX}" attacker="${CONTAINER_PREFIX}-attackerap-${SUFFIX}"
  local ep="tcp://127.0.0.1:7777"

  mk_net "$net"
  start_uart "$uart" "$net"
  start_plain "$agent" "$net"     # 只需 ssh client（image 內建），不需 sshd
  start_plain "$attacker" "$net"
  wait_uart_ready "$uart"
  uart_sshd_up "$uart"            # 方向反轉：sshd 改跑在 uart 容器上，agent 主動連進來

  # 斷言①：agent 尚未 -L 前，其自身 remote 狀態應為空；uart 從未呼叫 remote，順帶驗證同型別檢查
  assert_default_off "$uart" "$agent" "$ep" root
  assert_role_default_off "$agent"
  local pid_before; pid_before=$(uart_daemon_pid "$uart")
  local uart_sock; uart_sock=$(uart_socket_path "$uart")
  log "  uart serialwrapd.sock = ${uart_sock}"

  local open_json; open_json=$(role_open "$agent" -L --remote-socket "$uart_sock" "tester@${uart}:7777")
  assert_ok_true "$open_json" "拓樸4 agent -L pull connect"
  assert_field_eq "$open_json" status active "拓樸4 agent -L pull connect"

  assert_session_and_cmd "$agent" root "$ep"
  assert_pid_unchanged "$uart" "$pid_before" "拓樸4 -L pull 後"

  # 斷言⑤：loopback 不變量（-L 轉發只綁 agent 自身 127.0.0.1）+ 獨立 attacker 容器連不到
  assert_loopback_bind "$agent" 7777
  # BC-24：daemon 子指令屬本機管理，非 loopback endpoint 在連線前即回 REMOTE_NOT_SUPPORTED，驗不到可達性；
  # 改用一般 RPC（session list），由實際連線失敗（SOCKET_ERROR）證明 daemon 只綁 loopback。
  local atk_out; atk_out=$(endpoint_exec "$attacker" root "tcp://${agent}:7777" session list)
  assert_ok_false "$atk_out" "拓樸4 attacker 應無法連 ${agent}:7777"
  [[ "$(jpath "$atk_out" error_code)" == "SOCKET_ERROR" ]] \
    || fail "拓樸4 attacker：預期 error_code=SOCKET_ERROR，實得：$atk_out"
  log "assertion⑤（loopback+attacker 隔離）PASS：拓樸4"

  local closed; closed=$(role_close_all "$agent")
  assert_ok_true "$closed" "拓樸4 remote close all"
  sleep 1
  assert_default_off "$uart" "$agent" "$ep" root
  assert_role_default_off "$agent"
  assert_pid_unchanged "$uart" "$pid_before" "拓樸4 close 後（assertion④）"

  teardown_now "$uart" "$agent" "$attacker" -- "$net"
  log "=== 拓樸 4／agent_pull：PASS ==="
}

# ══════════════════════════ 額外／斷言⑦：GatewayPorts yes fail-closed ══════════════════════════
topology_gatewayports_failclosed() {
  log "=== 額外／斷言⑦：GatewayPorts yes relay 的 fail-closed 驗證 ==="
  local net="${NETWORK_PREFIX}_gw_${SUFFIX}"
  local uart="${CONTAINER_PREFIX}-uartgw-${SUFFIX}" relay="${CONTAINER_PREFIX}-relaygw-${SUFFIX}"
  local ep="tcp://127.0.0.1:7777"
  local sock=/home/tester/.sw-relay/gw.sock

  mk_net "$net"
  start_uart "$uart" "$net"
  start_role "$relay" "$net" gwyes
  wait_uart_ready "$uart"
  [[ "$(docker exec "$relay" grep -c '^GatewayPorts yes' /etc/ssh/sshd_config.gwyes)" == "1" ]] \
    || fail "$relay：sshd_config.gwyes 內容不符預期，前置條件不成立"

  local pid_before; pid_before=$(uart_daemon_pid "$uart")

  local tcp_json; tcp_json=$(uart_open "$uart" "tester@${relay}:7777")
  assert_ok_false "$tcp_json" "assertion⑦：tcp -R against GatewayPorts yes 應失敗"
  local ec; ec=$(jpath "$tcp_json" error_code)
  [[ "$ec" == "REMOTE_BIND_UNVERIFIED" ]] \
    || fail "assertion⑦：預期 error_code=REMOTE_BIND_UNVERIFIED，實得 $ec（$tcp_json）"

  local st n relay_ss
  st=$(uart_status "$uart")
  n=$(tunnels_count "$st")
  [[ "$n" == "0" ]] || fail "assertion⑦：fail-closed 後仍有殘留隧道：$st"
  assert_no_tunnel_process "$uart" tester
  relay_ss=$(docker exec "$relay" ss -ltn 2>/dev/null | grep ':7777' || true)
  [[ -z "$relay_ss" ]] || fail "assertion⑦：relay 仍殘留 :7777 listener：$relay_ss"
  assert_pid_unchanged "$uart" "$pid_before" "assertion⑦ tcp fail-closed 後"
  log "assertion⑦a（GatewayPorts yes → REMOTE_BIND_UNVERIFIED 無殘留）PASS"

  local sock_json; sock_json=$(uart_open "$uart" --remote-socket "$sock" "tester@${relay}:7777")
  assert_ok_true "$sock_json" "assertion⑦：--remote-socket against GatewayPorts yes 應仍成功"
  assert_field_eq "$sock_json" status active "assertion⑦：--remote-socket against GatewayPorts yes 應仍成功"
  assert_pid_unchanged "$uart" "$pid_before" "assertion⑦ remote-socket 成功後"
  log "assertion⑦b（GatewayPorts yes + --remote-socket 不受影響、仍成功）PASS"

  uart_close_all "$uart" >/dev/null
  docker exec "$relay" rm -f "$sock" >/dev/null 2>&1 || true
  sleep 1

  # 補：⑦b（--remote-socket 成功案例）的 teardown 收尾重查（原本只有⑦a tcp fail-closed
  # 分支有此複查，remote-socket 成功分支的 close 若有 teardown 迴歸不會被抓到）。
  # 沿用其他拓樸關閉後共用的 assert_default_off（無殘留 state／ssh 行程、endpoint 不可連）。
  assert_default_off "$uart" "$relay" "$ep" root
  assert_pid_unchanged "$uart" "$pid_before" "assertion⑦ remote-socket close 後（收尾重查）"
  log "assertion⑦c（--remote-socket close 後收尾重查：復歸預設不啟用）PASS"

  teardown_now "$uart" "$relay" -- "$net"
  log "=== 額外／斷言⑦：PASS ==="
}

# ══════════════════════════ main ══════════════════════════
main() {
  local sel="${1:-all}"
  case "$sel" in
    direct|nat_host|dual_nat|agent_pull|gwports|all) : ;;
    *) fail "未知拓樸參數：${sel}（可用：direct|nat_host|dual_nat|agent_pull|gwports|all）" ;;
  esac

  if [[ "$SKIP_BUILD" != "1" ]]; then
    log "build image: ${IMAGE_TAG}"
    local build_args=(--progress=plain -t "${IMAGE_TAG}")
    if [[ -n "$DOCKERFILE" ]]; then
      build_args+=(-f "${DOCKERFILE}")
    fi
    DOCKER_BUILDKIT=1 docker build "${build_args[@]}" "${ROOT_DIR}" || fail "docker build 失敗"
  else
    log "use prebuilt image: ${IMAGE_TAG}"
  fi

  case "$sel" in
    direct)     topology_direct ;;
    nat_host)   topology_nat_host ;;
    dual_nat)   topology_dual_nat ;;
    agent_pull) topology_agent_pull ;;
    gwports)    topology_gatewayports_failclosed ;;
    all)
      topology_direct
      topology_nat_host
      topology_dual_nat
      topology_agent_pull
      topology_gatewayports_failclosed
      ;;
  esac

  log "remote-tunnel acceptance: PASS"
}

main "${1:-all}"
