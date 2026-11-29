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

_find_first_ready_row() {
  local obj="$1"
  printf '%s' "${obj}" | jq -c '.sessions[]? | select(.state=="READY")' | head -n 1
}

_find_first_console_row() {
  local obj="$1"
  local row
  row="$(_find_first_ready_row "${obj}")"
  if [[ -n "${row}" ]]; then
    printf '%s' "${row}"
    return 0
  fi
  printf '%s' "${obj}" | jq -c '.sessions[]? | select(.state=="ATTACHED")' | head -n 1
}

_find_first_reprobe_row() {
  local obj="$1"
  printf '%s' "${obj}" | jq -c '
    .sessions[]?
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
    (((.last_error // "") == "PROMPT_UNAVAILABLE")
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
  pick="$(printf '%s' "${obj}" | jq -r --arg com "${PREFERRED_COM}" '.sessions[]? | select(.com==$com) | .com' | head -n 1)"
  if [[ -n "${pick}" ]]; then
    printf '%s' "${pick}"
    return 0
  fi
  printf '%s' "${obj}" | jq -r '.sessions[]?.com' | head -n 1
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
      script -qef -c "${cmdline}" "${logfile}"
      return $?
    fi
    echo "minicom_router: warning: MINICOM_CAPTURE_MODE=script requested but 'script' command not found; auto transcript disabled" >&2
  fi
  if [[ -n "${logfile}" && "${capture_mode}" == "minicom" ]]; then
    cmd+=("-C" "${logfile}")
  fi
  "${cmd[@]}"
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
      state="$(printf '%s' "${row}" | jq -r '.state // ""')"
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
      state="$(printf '%s' "${row}" | jq -r '.state // "unavailable"')"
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
  if [[ "$(printf '%s' "${row}" | jq -r '.state // ""')" == "READY" ]]; then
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
      state="$(printf '%s' "${row}" | jq -r '.state // ""')"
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

_run_broker_minicom() {
  local row="$1"
  shift
  local sel
  local com_name
  local attach_json
  local client_id
  local vtty

  sel="$(printf '%s' "${row}" | jq -r '.com // .session_id')"
  com_name="$(printf '%s' "${row}" | jq -r '.com // "COMX"')"
  attach_json="$(_attach_console_json "${sel}")"
  if [[ "$(printf '%s' "${attach_json}" | jq -r '.ok // false')" != "true" ]]; then
    return 1
  fi
  client_id="$(printf '%s' "${attach_json}" | jq -r '.client_id // ""')"
  vtty="$(printf '%s' "${attach_json}" | jq -r '.vtty // ""')"
  if [[ -z "${client_id}" || -z "${vtty}" ]]; then
    return 1
  fi

  cleanup() {
    SW session console-detach --selector "${sel}" --client-id "${client_id}" >/dev/null 2>&1 || true
  }
  trap cleanup EXIT INT TERM
  local rc
  if _exec_minicom "${vtty}" "${com_name}" "$@"; then
    rc=0
  else
    rc=$?
  fi
  trap - EXIT INT TERM
  cleanup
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
    if [[ -n "${row}" && "$(printf '%s' "${row}" | jq -r '.state // ""')" != "READY" && "$(printf '%s' "${row}" | jq -r '.state // ""')" != "ATTACHED" && "${ATTACH_WHEN_NOT_READY}" == "1" ]]; then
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
    state="$(printf '%s' "${row}" | jq -r '.state // ""')"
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
