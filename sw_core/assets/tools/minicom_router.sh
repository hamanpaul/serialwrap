#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -x "${SCRIPT_DIR}/serialwrap" ]]; then
  BASE_DIR="${SCRIPT_DIR}"
elif [[ -x "${SCRIPT_DIR}/../serialwrap" ]]; then
  BASE_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
else
  BASE_DIR="${SCRIPT_DIR}"
fi

SERIALWRAP_BIN="${SERIALWRAP_BIN:-${BASE_DIR}/serialwrap}"
# 不再硬編 socket/profile：改由 serialwrap CLI 依 config.yaml / XDG / SERIALWRAP_* 解析（Codex #3/#5），
# 確保與 daemon 單一事實來源一致，且 throwaway（只設 SERIALWRAP_RUN_DIR）也能正確隔離、不誤連全域 /tmp。
# 僅當使用者明確設定 SERIALWRAP_SOCKET 時，才以 --socket 覆寫 CLI 的自動解析。
SW() {
  if [[ -n "${SERIALWRAP_SOCKET:-}" ]]; then
    "${SERIALWRAP_BIN}" --socket "${SERIALWRAP_SOCKET}" "$@"
  else
    "${SERIALWRAP_BIN}" "$@"
  fi
}
AUTO_START_DAEMON="${SERIALWRAP_AUTO_START_DAEMON:-1}"
ATTACH_WHEN_NOT_READY="${SERIALWRAP_ATTACH_WHEN_NOT_READY:-1}"
ATTACH_WAIT_TICKS="${SERIALWRAP_ATTACH_WAIT_TICKS:-60}"
MINICOM_WAIT_READY="${MINICOM_WAIT_READY:-0}"
MINICOM_WAIT_READY_TICKS="${MINICOM_WAIT_READY_TICKS:-120}"
PREFERRED_COM="${SERIALWRAP_PREFERRED_COM:-COM0}"
MINICOM_BIN="${MINICOM_BIN:-/usr/bin/minicom}"
MINICOM_DEFAULT_COLOR="${MINICOM_DEFAULT_COLOR:-on}"
MINICOM_AUTO_CAPTURE="${MINICOM_AUTO_CAPTURE:-1}"
BLOG_DIR="${BLOG_DIR:-${HOME}/b-log}"
MINICOM_CAPTURE_WRAPPER_WAS_SET=0
if [[ -v MINICOM_CAPTURE_WRAPPER ]]; then
  MINICOM_CAPTURE_WRAPPER_WAS_SET=1
fi
MINICOM_CAPTURE_WRAPPER="${MINICOM_CAPTURE_WRAPPER:-}"
MINICOM_CAPTURE_MODE="${MINICOM_CAPTURE_MODE:-}"
# issue 329：broker console 的 vtty 消失（daemon 重啟或 console 被關閉）時的重接設定。
MINICOM_RECONNECT_TIMEOUT_S="${SERIALWRAP_MINICOM_RECONNECT_TIMEOUT_S:-60}"
MINICOM_WATCH_INTERVAL_S="${SERIALWRAP_MINICOM_WATCH_INTERVAL_S:-1}"
MINICOM_RECONNECT_MAX="${SERIALWRAP_MINICOM_RECONNECT_MAX:-20}"
# 非空時 `_exec_minicom` 把啟動的子行程 PID 寫入此檔（只有 broker 路徑會設）。
_MINICOM_PIDFILE=""

_shell_join() {
  local -a quoted
  quoted=()
  local arg
  for arg in "$@"; do
    printf -v arg '%q' "${arg}"
    quoted+=("${arg}")
  done
  local IFS=' '
  printf '%s' "${quoted[*]}"
}

_resolve_capture_mode() {
  if [[ -n "${MINICOM_CAPTURE_MODE}" ]]; then
    case "${MINICOM_CAPTURE_MODE}" in
      script|minicom|off)
        printf '%s' "${MINICOM_CAPTURE_MODE}"
        return 0
        ;;
      *)
        echo "minicom_router: invalid MINICOM_CAPTURE_MODE='${MINICOM_CAPTURE_MODE}' (expected script, minicom, or off)" >&2
        return 2
        ;;
    esac
  fi

  if [[ "${MINICOM_CAPTURE_WRAPPER_WAS_SET}" == "1" ]]; then
    if [[ "${MINICOM_CAPTURE_WRAPPER}" == "1" ]]; then
      printf 'script'
    else
      printf 'minicom'
    fi
    return 0
  fi

  printf 'minicom'
}

selector=""
if [[ $# -gt 0 && "${1}" != -* ]]; then
  selector="${1}"
  shift
fi

user_device=""
if [[ $# -gt 0 ]]; then
  _args_copy=("$@")
  _kept=()
  _i=0
  while [[ $_i -lt ${#_args_copy[@]} ]]; do
    if [[ "${_args_copy[$_i]}" == "-D" && $((_i + 1)) -lt ${#_args_copy[@]} ]]; then
      user_device="${_args_copy[$((_i + 1))]}"
      ((_i += 2))
    elif [[ "${_args_copy[$_i]}" == -D?* ]]; then
      user_device="${_args_copy[$_i]#-D}"
      ((_i += 1))
    else
      _kept+=("${_args_copy[$_i]}")
      ((_i += 1))
    fi
  done
  if [[ ${#_kept[@]} -gt 0 ]]; then
    set -- "${_kept[@]}"
  else
    set --
  fi
fi

_get_sessions_json() {
  SW session list 2>/dev/null || true
}

_json_ok() {
  local obj="$1"
  [[ "$(printf '%s' "${obj}" | jq -r '.ok // false')" == "true" ]]
}

_find_row_by_selector() {
  local obj="$1"
  local sel="$2"
  printf '%s' "${obj}" | jq -c --arg sel "${sel}" '.sessions[]? | select(.alias==$sel or .com==$sel or .session_id==$sel)' | head -n 1
}

# BC-50：所有開啟、等待與重接判斷共用；最後已知 READY／ATTACHED 不代表目前可用。
_row_state() {
  printf '%s' "$1" | jq -r 'if .stale == true then "未回應" else .state // "" end'
}

_find_first_ready_row() {
  local obj="$1"
  printf '%s' "${obj}" | jq -c '.sessions[]? | select(.stale != true and .state=="READY")' | head -n 1
}

_find_first_console_row() {
  local obj="$1"
  local row
  row="$(_find_first_ready_row "${obj}")"
  if [[ -n "${row}" ]]; then
    printf '%s' "${row}"
    return 0
  fi
  printf '%s' "${obj}" | jq -c '.sessions[]? | select(.stale != true and .state=="ATTACHED")' | head -n 1
}

_find_first_reprobe_row() {
  local obj="$1"
  printf '%s' "${obj}" | jq -c '
    .sessions[]?
    | select(.stale != true)
    | select(.state!="READY")
    | select(
        ((.last_error // "") == "PROMPT_UNAVAILABLE")
        or ((.last_error // "") == "PROMPT_TIMEOUT")
        or ((.last_error // "") | endswith("_PROMPT_TIMEOUT"))
        or ((.last_error // "") == "RX_FLOOD")
        or ((.last_error // "") == "TRANSPORT_STALL")
        or ((.reprobe_attempts // 0) > 0)
        or (.reprobe_exhausted // false)
      )
  ' | head -n 1
}

_row_needs_reprobe_hint() {
  local row="$1"
  [[ "$(printf '%s' "${row}" | jq -r '
    (.stale != true) and (((.last_error // "") == "PROMPT_UNAVAILABLE")
      or ((.last_error // "") == "PROMPT_TIMEOUT")
      or ((.last_error // "") | endswith("_PROMPT_TIMEOUT"))
      or ((.last_error // "") == "RX_FLOOD")
      or ((.last_error // "") == "TRANSPORT_STALL")
      or ((.reprobe_attempts // 0) > 0)
      or (.reprobe_exhausted // false))
  ')" == "true" ]]
}

_find_attach_selector_default() {
  local obj="$1"
  local pick
  pick="$(printf '%s' "${obj}" | jq -r --arg com "${PREFERRED_COM}" '.sessions[]? | select(.stale != true and .com==$com) | .com' | head -n 1)"
  if [[ -n "${pick}" ]]; then
    printf '%s' "${pick}"
    return 0
  fi
  printf '%s' "${obj}" | jq -r '.sessions[]? | select(.stale != true) | .com' | head -n 1
}

_exec_minicom() {
  local device="$1"
  local com_name="$2"
  shift 2

  local -a user_args
  user_args=("$@")
  local has_capture=0
  local has_color=0
  local i=0
  local arg=""

  while [[ $i -lt ${#user_args[@]} ]]; do
    arg="${user_args[$i]}"
    if [[ "${arg}" == "-C" || "${arg}" == --capturefile || "${arg}" == --capturefile=* || "${arg}" == -C* ]]; then
      has_capture=1
    fi
    if [[ "${arg}" == "-c" || "${arg}" == --color || "${arg}" == --color=* || "${arg}" == -c* ]]; then
      has_color=1
    fi
    ((i += 1))
  done

  local -a extra_args
  extra_args=()
  if [[ "${has_color}" -eq 0 && -n "${MINICOM_DEFAULT_COLOR}" ]]; then
    extra_args+=("--color=${MINICOM_DEFAULT_COLOR}")
  fi

  local logfile=""
  local capture_mode
  capture_mode="$(_resolve_capture_mode)" || return $?

  if [[ "${has_capture}" -eq 0 && "${MINICOM_AUTO_CAPTURE}" == "1" && "${capture_mode}" != "off" ]]; then
    mkdir -p "${BLOG_DIR}"
    local ts
    ts="$(date +%y%m%d-%H%M%S)"
    local safe_com
    safe_com="$(printf '%s' "${com_name}" | tr -c 'A-Za-z0-9._+-' '_')"
    logfile="${BLOG_DIR}/mini_${safe_com}_${ts}.log"
  fi

  local -a cmd
  cmd=("${MINICOM_BIN}" -D "${device}" "${extra_args[@]}" "${user_args[@]}")
  if [[ -n "${logfile}" && "${capture_mode}" == "script" ]]; then
    if command -v script >/dev/null 2>&1; then
      local cmdline
      cmdline="$(_shell_join "${cmd[@]}")"
      _run_recorded script -qef -c "${cmdline}" "${logfile}"
      return $?
    fi
    echo "minicom_router: warning: MINICOM_CAPTURE_MODE=script requested but 'script' command not found; auto transcript disabled" >&2
  fi
  if [[ -n "${logfile}" && "${capture_mode}" == "minicom" ]]; then
    cmd+=("-C" "${logfile}")
  fi
  _run_recorded "${cmd[@]}"
}

# issue 329：在前景執行指令；`_MINICOM_PIDFILE` 非空時先把子行程 PID 寫入該檔再 exec（PID 即 minicom／script 本身，
# 父行程為本 router）。前景執行讓 minicom 照舊取得終端機輸入與訊號。
_run_recorded() {
  if [[ -n "${_MINICOM_PIDFILE}" ]]; then
    "${BASH:-bash}" -c 'printf "%s\n" "$$" > "$0" && exec "$@"' "${_MINICOM_PIDFILE}" "$@"
  else
    "$@"
  fi
}

# issue 329：PID 是否為指定父行程（本 router）的直接子行程；只結束自己啟動的 minicom，不碰別人的。
_is_own_child() {
  local pid="$1"
  local parent="$2"
  local stat=""
  local rest=""
  local ppid=""
  [[ "${pid}" =~ ^[0-9]+$ ]] || return 1
  if [[ -r "/proc/${pid}/stat" ]]; then
    stat="$(<"/proc/${pid}/stat")" || return 1
    rest="${stat##*) }"
    read -r _ ppid _ <<<"${rest}"
  else
    ppid="$(ps -o ppid= -p "${pid}" 2>/dev/null | tr -d ' ')" || return 1
  fi
  [[ -n "${ppid}" && "${ppid}" == "${parent}" ]]
}

# issue 329：背景監看 broker console 的 vtty。啟動時存在、之後消失（PTY master 已關閉：daemon 重啟或 console 被關閉；
# minicom 仍開著 slave 時該編號不會被重用）時寫入旗標檔，並以 SIGTERM 結束 PID 檔記錄、且確為本 router 子行程的
# minicom。minicom 已結束或 router 已不在時即停止。
_watch_minicom() {
  local vtty="$1"
  local pidfile="$2"
  local flag="$3"
  local parent="$4"
  local pid=""
  local vanished=0
  set +e
  [[ -e "${vtty}" ]] || return 0
  while kill -0 "${parent}" 2>/dev/null; do
    if [[ -z "${pid}" && -s "${pidfile}" ]]; then
      pid="$(<"${pidfile}")"
    fi
    if [[ -n "${pid}" ]] && ! kill -0 "${pid}" 2>/dev/null; then
      return 0
    fi
    if [[ "${vanished}" == "0" && ! -e "${vtty}" ]]; then
      vanished=1
      printf 'vanished\n' > "${flag}"
    fi
    if [[ "${vanished}" == "1" && -n "${pid}" ]]; then
      if _is_own_child "${pid}" "${parent}"; then
        kill -TERM "${pid}" 2>/dev/null
      fi
      return 0
    fi
    sleep "${MINICOM_WATCH_INTERVAL_S}"
  done
  return 0
}

_ensure_daemon() {
  local state_json
  state_json="$(_get_sessions_json)"
  if _json_ok "${state_json}"; then
    printf '%s' "${state_json}"
    return 0
  fi
  if [[ "${AUTO_START_DAEMON}" != "1" ]]; then
    printf '%s' "${state_json}"
    return 0
  fi
  local mode
  mode="$("${SERIALWRAP_BIN}" supervision-mode 2>/dev/null || echo on-demand)"
  if [[ "${mode}" != "on-demand" ]]; then
    echo "serialwrap: daemon 由 systemd 管理（${mode}），不自動啟動。請執行: systemctl --user start serialwrap（或 system 模式: sudo systemctl start serialwrap）" >&2
    printf '%s' "${state_json}"
    return 0
  fi
  SW daemon start >/dev/null 2>&1 || true
  for _ in $(seq 1 30); do
    state_json="$(_get_sessions_json)"
    if _json_ok "${state_json}"; then
      break
    fi
    sleep 0.1
  done
  printf '%s' "${state_json}"
}

_wait_console_row() {
  local sel="$1"
  local row=""
  local state_json=""

  for _ in $(seq 1 "${ATTACH_WAIT_TICKS}"); do
    state_json="$(_get_sessions_json)"
    if ! _json_ok "${state_json}"; then
      sleep 0.2
      continue
    fi
    row="$(_find_row_by_selector "${state_json}" "${sel}")"
    if [[ -n "${row}" ]]; then
      local state
      state="$(_row_state "${row}")"
      if [[ "${state}" == "READY" || "${state}" == "ATTACHED" ]]; then
        printf '%s' "${row}"
        return 0
      fi
    fi
    sleep 0.2
  done
  return 1
}

_ATTACH_WAIT_ROW=""
_ATTACH_WAIT_STATE_JSON=""
_ATTACH_WAIT_STATE_REFRESHED=0
_ATTACH_WAIT_FAILURE_REPORTED=0

_attach_and_wait_console_row() {
  local sel="$1"
  local attach_json=""
  local attach_status=0
  local attach_error="-"
  local wait_status=0
  local row=""
  local state_json=""
  local state="unavailable"
  local last_error="-"
  local reprobe_attempts=0
  local reprobe_exhausted=false

  _ATTACH_WAIT_ROW=""
  _ATTACH_WAIT_STATE_JSON=""
  _ATTACH_WAIT_STATE_REFRESHED=0

  if attach_json="$(SW session attach --selector "${sel}" 2>/dev/null)"; then
    attach_status=0
  else
    attach_status=$?
  fi
  attach_error="$(printf '%s' "${attach_json}" | jq -r '.error_code // "-"' 2>/dev/null || printf '-')"

  if row="$(_wait_console_row "${sel}")"; then
    _ATTACH_WAIT_ROW="${row}"
    return 0
  else
    wait_status=$?
  fi

  state_json="$(_get_sessions_json)"
  _ATTACH_WAIT_STATE_JSON="${state_json}"
  _ATTACH_WAIT_STATE_REFRESHED=1
  if _json_ok "${state_json}" 2>/dev/null; then
    row="$(_find_row_by_selector "${state_json}" "${sel}")"
    if [[ -n "${row}" ]]; then
      state="$(_row_state "${row}")"
      last_error="$(printf '%s' "${row}" | jq -r '.last_error // "-"')"
      reprobe_attempts="$(printf '%s' "${row}" | jq -r '.reprobe_attempts // 0')"
      reprobe_exhausted="$(printf '%s' "${row}" | jq -r '.reprobe_exhausted // false')"
      if [[ "${state}" == "READY" || "${state}" == "ATTACHED" ]]; then
        _ATTACH_WAIT_ROW="${row}"
        return 0
      fi
      _ATTACH_WAIT_ROW="${row}"
    fi
  fi

  echo "minicom_router: attach/wait failed (selector=${sel}, attach_exit=${attach_status}, attach_error=${attach_error}, wait_exit=${wait_status}, state=${state}, last_error=${last_error}, reprobe_attempts=${reprobe_attempts}, reprobe_exhausted=${reprobe_exhausted})" >&2
  _ATTACH_WAIT_FAILURE_REPORTED=1
  return 1
}

_wait_ready_row() {
  local sel="$1"
  local row=""
  row="$(_wait_console_row "${sel}")" || return 1
  if [[ "$(_row_state "${row}")" == "READY" ]]; then
      printf '%s' "${row}"
      return 0
  fi
  return 1
}

_wait_ready_only_row() {
  local sel="$1"
  local row=""
  local state_json=""
  local state=""

  for _ in $(seq 1 "${MINICOM_WAIT_READY_TICKS}"); do
    state_json="$(_get_sessions_json)"
    if ! _json_ok "${state_json}"; then
      sleep 0.5
      continue
    fi
    row="$(_find_row_by_selector "${state_json}" "${sel}")"
    if [[ -n "${row}" ]]; then
      state="$(_row_state "${row}")"
      if [[ "${state}" == "READY" ]]; then
        printf '%s' "${row}"
        return 0
      fi
    fi
    sleep 0.5
  done
  return 1
}

_attach_console_json() {
  local sel="$1"
  SW session console-attach --selector "${sel}" --label "minicom:$$" 2>/dev/null || true
}

_BROKER_SEL=""
_BROKER_CID=""
_BROKER_VTTY=""
_BROKER_TMP=""
_BROKER_INTERRUPTED=0
_BROKER_LAST_STATE=""

# 向 daemon 要一個 console；成功時設 `_BROKER_CID`／`_BROKER_VTTY`。
_broker_attach() {
  local sel="$1"
  local attach_json
  local cid
  local vt
  attach_json="$(_attach_console_json "${sel}")"
  if [[ "$(printf '%s' "${attach_json}" | jq -r '.ok // false')" != "true" ]]; then
    return 1
  fi
  cid="$(printf '%s' "${attach_json}" | jq -r '.client_id // ""')"
  vt="$(printf '%s' "${attach_json}" | jq -r '.vtty // ""')"
  if [[ -z "${cid}" || -z "${vt}" ]]; then
    return 1
  fi
  _BROKER_CID="${cid}"
  _BROKER_VTTY="${vt}"
}

_broker_detach() {
  if [[ -n "${_BROKER_SEL}" && -n "${_BROKER_CID}" ]]; then
    SW session console-detach --selector "${_BROKER_SEL}" --client-id "${_BROKER_CID}" >/dev/null 2>&1 || true
  fi
  _BROKER_CID=""
}

_broker_cleanup() {
  _broker_detach
  if [[ -n "${_BROKER_TMP}" && -d "${_BROKER_TMP}" ]]; then
    rm -rf -- "${_BROKER_TMP}"
  fi
  _BROKER_TMP=""
}

# issue 329：vtty 消失後，在 `MINICOM_RECONNECT_TIMEOUT_S` 內等 session 進入 READY／ATTACHED 並取得新的 console。
_broker_reattach_wait() {
  local sel="$1"
  local deadline=$((SECONDS + MINICOM_RECONNECT_TIMEOUT_S))
  local state_json=""
  local row=""
  local state=""
  _BROKER_LAST_STATE="unavailable"
  while ((SECONDS < deadline)); do
    if [[ "${_BROKER_INTERRUPTED}" != "0" ]]; then
      return 1
    fi
    state_json="$(_get_sessions_json)"
    if _json_ok "${state_json}" 2>/dev/null; then
      row="$(_find_row_by_selector "${state_json}" "${sel}")"
      if [[ -n "${row}" ]]; then
        state="$(_row_state "${row}")"
        _BROKER_LAST_STATE="${state:-unknown}"
        if [[ "${state}" == "READY" || "${state}" == "ATTACHED" ]] && _broker_attach "${sel}"; then
          if [[ -e "${_BROKER_VTTY}" ]]; then
            return 0
          fi
          _broker_detach
        fi
      else
        _BROKER_LAST_STATE="session missing"
      fi
    else
      _BROKER_LAST_STATE="daemon unavailable"
    fi
    sleep "${MINICOM_WATCH_INTERVAL_S}"
  done
  return 1
}

_run_broker_minicom() {
  local row="$1"
  shift
  local sel
  local com_name
  local vtty
  local rc=0
  local watcher=""
  local pidfile=""
  local flag=""
  local reconnects=0
  local existed=0

  sel="$(printf '%s' "${row}" | jq -r '.com // .session_id')"
  com_name="$(printf '%s' "${row}" | jq -r '.com // "COMX"')"
  _BROKER_SEL="${sel}"
  if ! _broker_attach "${sel}"; then
    return 1
  fi
  _BROKER_INTERRUPTED=0
  _BROKER_TMP="$(mktemp -d "${TMPDIR:-/tmp}/serialwrap-minicom.XXXXXX" 2>/dev/null)" || _BROKER_TMP=""

  trap _broker_cleanup EXIT
  trap '_BROKER_INTERRUPTED=130' INT
  trap '_BROKER_INTERRUPTED=143' TERM
  while :; do
    vtty="${_BROKER_VTTY}"
    watcher=""
    # 只有啟動時存在、之後消失的 vtty 才算消失（不存在的路徑照舊交給 minicom 自行回報）。
    existed=0
    if [[ -e "${vtty}" ]]; then
      existed=1
    fi
    if [[ -n "${_BROKER_TMP}" ]]; then
      pidfile="${_BROKER_TMP}/minicom.pid"
      flag="${_BROKER_TMP}/vanished"
      rm -f -- "${pidfile}" "${flag}"
      _watch_minicom "${vtty}" "${pidfile}" "${flag}" "$$" &
      watcher=$!
      _MINICOM_PIDFILE="${pidfile}"
    fi
    if _exec_minicom "${vtty}" "${com_name}" "$@"; then
      rc=0
    else
      rc=$?
    fi
    _MINICOM_PIDFILE=""
    if [[ -n "${watcher}" ]]; then
      kill "${watcher}" 2>/dev/null || true
      wait "${watcher}" 2>/dev/null || true
    fi
    if [[ "${_BROKER_INTERRUPTED}" != "0" ]]; then
      rc="${_BROKER_INTERRUPTED}"
      break
    fi
    # 正常退出（vtty 仍在、監看未見消失）：照舊結束，不重接。沒有暫存目錄（無法監看）時同樣不重接。
    if [[ -z "${_BROKER_TMP}" || "${existed}" == "0" ]] || [[ ! -s "${flag}" && -e "${vtty}" ]]; then
      break
    fi
    reconnects=$((reconnects + 1))
    echo "minicom_router: ${vtty} 已消失（daemon 重啟或 console 已被關閉），已結束本工具啟動的 minicom；等待 ${sel} 可用後接上新的 vtty（上限 ${MINICOM_RECONNECT_TIMEOUT_S} 秒）" >&2
    _broker_detach
    if ((reconnects > MINICOM_RECONNECT_MAX)); then
      echo "minicom_router: ${sel} 的 vtty 已連續消失 ${reconnects} 次（上限 ${MINICOM_RECONNECT_MAX}）；結束，不再重接" >&2
      rc=3
      break
    fi
    if ! _broker_reattach_wait "${sel}"; then
      if [[ "${_BROKER_INTERRUPTED}" != "0" ]]; then
        rc="${_BROKER_INTERRUPTED}"
        break
      fi
      echo "minicom_router: ${MINICOM_RECONNECT_TIMEOUT_S} 秒內 ${sel} 沒有可用的 console（最後狀態：${_BROKER_LAST_STATE}）；結束。daemon 恢復後請重新執行 serialwrap-minicom，或以 '${SERIALWRAP_BIN} session list' 查看新的 vtty" >&2
      rc=3
      break
    fi
    echo "minicom_router: 已接上 ${sel} 的新 vtty：${_BROKER_VTTY}" >&2
  done
  trap - EXIT INT TERM
  _broker_cleanup
  return "${rc}"
}

state_json="$(_ensure_daemon)"

if _json_ok "${state_json}"; then
  if [[ -z "${selector}" ]]; then
    row="$(_find_first_console_row "${state_json}")"
    if [[ -z "${row}" && "${ATTACH_WHEN_NOT_READY}" == "1" ]]; then
      selector="$(_find_attach_selector_default "${state_json}")"
      if [[ -n "${selector}" ]]; then
        if _attach_and_wait_console_row "${selector}"; then
          :
        fi
        row="${_ATTACH_WAIT_ROW}"
        if [[ "${_ATTACH_WAIT_STATE_REFRESHED}" == "1" ]]; then
          state_json="${_ATTACH_WAIT_STATE_JSON}"
        fi
      fi
    fi
  else
    row="$(_find_row_by_selector "${state_json}" "${selector}")"
    if [[ -n "${row}" && "$(_row_state "${row}")" == "未回應" ]]; then
      echo "minicom_router: ${selector} 未回應（actor_unresponsive）；請稍後重試" >&2
      exit 2
    fi
    if [[ -n "${row}" && "$(_row_state "${row}")" != "READY" && "$(_row_state "${row}")" != "ATTACHED" && "${ATTACH_WHEN_NOT_READY}" == "1" ]]; then
      if _attach_and_wait_console_row "${selector}"; then
        :
      fi
      row="${_ATTACH_WAIT_ROW}"
      if [[ "${_ATTACH_WAIT_STATE_REFRESHED}" == "1" ]]; then
        state_json="${_ATTACH_WAIT_STATE_JSON}"
      fi
    fi
  fi

  if [[ -n "${row:-}" ]]; then
    state="$(_row_state "${row}")"
  else
    state=""
  fi
  if [[ -n "${row:-}" && ( "${state}" == "READY" || "${state}" == "ATTACHED" ) ]]; then
    _run_broker_minicom "${row}" "$@"
    exit $?
  fi
fi

if [[ -n "${user_device:-}" ]]; then
  _exec_minicom "${user_device}" "DIRECT" "$@"
  exit $?
fi

if [[ -n "${MINICOM_RAW_DEVICE:-}" ]]; then
  _exec_minicom "${MINICOM_RAW_DEVICE}" "RAW" "$@"
  exit $?
fi

if [[ "${_ATTACH_WAIT_FAILURE_REPORTED}" == "1" && "${MINICOM_WAIT_READY}" != "1" ]]; then
  exit 2
fi

if [[ "${_ATTACH_WAIT_FAILURE_REPORTED}" == "1" && "${MINICOM_WAIT_READY}" == "1" && -n "${selector:-}" ]]; then
  echo "minicom_router: MINICOM_WAIT_READY=1，等待 ${selector} 進入 READY（上限 ${MINICOM_WAIT_READY_TICKS} 次輪詢）" >&2
  ready_row="$(_wait_ready_only_row "${selector}")" || ready_row=""
  if [[ -n "${ready_row}" ]]; then
    _run_broker_minicom "${ready_row}" "$@"
    exit $?
  fi
  echo "minicom_router: 等待 READY 逾時（selector=${selector}）；可稍後重試或手動 recover" >&2
  echo "hint: ${SERIALWRAP_BIN} daemon start" >&2
  echo "hint: ${SERIALWRAP_BIN} session list" >&2
  exit 2
fi

reprobe_row=""
if [[ "$(printf '%s' "${state_json:-}" | jq -r '.ok // false' 2>/dev/null || printf 'false')" == "true" ]]; then
  if [[ "${MINICOM_WAIT_READY}" == "1" && "${_ATTACH_WAIT_FAILURE_REPORTED}" == "1" && -n "${selector:-}" ]]; then
    candidate_row="$(_find_row_by_selector "${state_json}" "${selector}")"
    if [[ -n "${candidate_row}" ]]; then
      reprobe_row="${candidate_row}"
    fi
  elif [[ -n "${row:-}" ]] && _row_needs_reprobe_hint "${row}"; then
    reprobe_row="${row}"
  elif [[ -n "${selector:-}" ]]; then
    candidate_row="$(_find_row_by_selector "${state_json}" "${selector}")"
    if [[ -n "${candidate_row}" ]] && _row_needs_reprobe_hint "${candidate_row}"; then
      reprobe_row="${candidate_row}"
    fi
  else
    reprobe_row="$(_find_first_reprobe_row "${state_json}")"
  fi

  if [[ -n "${reprobe_row}" ]]; then
    reprobe_sel="$(printf '%s' "${reprobe_row}" | jq -r '.com // .session_id // ""')"
    reprobe_state="$(printf '%s' "${reprobe_row}" | jq -r '.state // "-"')"
    reprobe_error="$(printf '%s' "${reprobe_row}" | jq -r '.last_error // "-"')"
    reprobe_attempts="$(printf '%s' "${reprobe_row}" | jq -r '.reprobe_attempts // 0')"
    reprobe_exhausted="$(printf '%s' "${reprobe_row}" | jq -r '.reprobe_exhausted // false')"
    echo "minicom_router: ${reprobe_sel:-session} 尚未 READY (state=${reprobe_state}, last_error=${reprobe_error}, reprobe_attempts=${reprobe_attempts})" >&2
    if [[ "${reprobe_exhausted}" == "true" ]]; then
      echo "minicom_router: serialwrap 自動重探已達上限；可手動執行 '${SERIALWRAP_BIN} session recover --selector ${reprobe_sel}'" >&2
    elif _row_needs_reprobe_hint "${reprobe_row}"; then
      echo "minicom_router: DUT 可能仍在開機，serialwrap 正在自動重探；可稍候，或手動執行 '${SERIALWRAP_BIN} session recover --selector ${reprobe_sel}'" >&2
    else
      echo "minicom_router: ${reprobe_sel} 尚未確認 READY；MINICOM_WAIT_READY=1 將依設定上限輪詢" >&2
    fi
    if [[ "${MINICOM_WAIT_READY}" == "1" && -n "${reprobe_sel}" ]]; then
      echo "minicom_router: MINICOM_WAIT_READY=1，等待 ${reprobe_sel} 進入 READY（上限 ${MINICOM_WAIT_READY_TICKS} 次輪詢）" >&2
      ready_row="$(_wait_ready_only_row "${reprobe_sel}")" || ready_row=""
      if [[ -n "${ready_row}" ]]; then
        _run_broker_minicom "${ready_row}" "$@"
        exit $?
      fi
      echo "minicom_router: 等待 READY 逾時；可稍後重試或手動 recover" >&2
    fi
  else
    echo "minicom_router: broker not ready, no READY/ATTACHED session, and MINICOM_RAW_DEVICE not set" >&2
  fi
  echo "sessions:" >&2
  printf '%s' "${state_json}" | jq -r '.sessions[]? | "  - \(.com) \(.alias) state=\(.state) last_error=\(.last_error // "-") reprobe_attempts=\(.reprobe_attempts // 0) reprobe_exhausted=\(.reprobe_exhausted // false)"' >&2 || true
else
  echo "minicom_router: broker not ready, no READY/ATTACHED session, and MINICOM_RAW_DEVICE not set" >&2
fi
echo "hint: ${SERIALWRAP_BIN} daemon start" >&2
echo "hint: ${SERIALWRAP_BIN} session list" >&2
exit 2
