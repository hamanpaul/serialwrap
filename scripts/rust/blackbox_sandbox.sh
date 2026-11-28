#!/usr/bin/env bash
# 黑箱管理面測試的 Linux 入口：真實根目錄唯讀，只允許本 worktree 寫入。
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
socket_args=()
while [[ "${1:-}" == --with-docker ]]; do
    case "$1" in
        --with-docker)
            # 只供 CI 的 L1.5 測試明確啟用；預設不暴露宿主 Docker 或 systemd socket。
            if ! docker_socket="$(readlink -e /var/run/docker.sock)" || [[ ! -S "$docker_socket" ]]; then
                echo '缺少 Docker Unix socket，證據不足' >&2
                exit 3
            fi
            socket_args=(--ro-bind "$docker_socket" /run/docker.sock)
            shift
            ;;
    esac
done
if [[ "$#" -eq 0 ]]; then
    echo '用法：blackbox_sandbox.sh [--with-docker] <命令> [參數...]' >&2
    exit 2
fi

needs_ci_thin_pair() {
    local executable="$1"
    local base="${executable##*/}"
    local marker_expression=""
    local keyword_expression=""
    local value
    local selector
    local pair_spec
    local pair_node
    local pair_file
    local pair_test
    local pair_markers
    local selector_path
    local selector_node
    local canonical_path
    local deselect_path
    local deselect_node
    local ignored_path
    local selected
    local filtered
    local -a selectors=()
    local -a deselected=()
    local -a ignored=()
    local -a pair_nodes=(
        "tests/contract_blackbox/test_cli_mgmt_update.py::test_update_rollback_ab_isolated|rust_only posix_pty pidns_rig"
        "tests/contract_blackbox/test_cli_mgmt_update.py::test_update_busy_l15_zero_tx|rust_only posix_pty pidns_rig"
        "tests/contract_blackbox/test_cli_mgmt_update.py::test_update_file_push_after_last_probe_l15|rust_only posix_pty pidns_rig"
        "tests/contract_blackbox/test_cli_mgmt_update.py::test_revert_new_daemon_push_not_aborted_l15|rust_only posix_pty pidns_rig"
        "tests/contract_blackbox/test_cli_mgmt_update.py::test_update_push_after_freeze_zero_tx_l15|rust_only posix_pty pidns_rig"
        "tests/contract_blackbox/test_cli_mgmt_update.py::test_update_background_triggers_zero_tx_in_drain_window_l15|rust_only posix_pty process_rpc pidns_rig"
        "tests/contract_blackbox/test_cli_mgmt_update.py::test_update_systemd_exit1_not_relaunched_l15|rust_only posix_pty supervisor_runtime"
        "tests/contract_blackbox/test_cli_mgmt_l15.py::test_autostart_l15_tx_once|rust_only process_rpc"
        "tests/contract_blackbox/test_cli_mgmt_l15.py::test_update_busy_l15_zero_tx|rust_only case pidns_rig"
        "tests/contract_blackbox/test_cli_mgmt_l15.py::test_update_file_push_after_last_probe_l15|rust_only case pidns_rig"
        "tests/contract_blackbox/test_cli_mgmt_l15.py::test_update_push_after_freeze_zero_tx_l15|rust_only case pidns_rig"
        "tests/contract_blackbox/test_s24_update_rollback.py::test_rollback_refuses_while_push[before_probe]|posix_pty process_rpc"
        "tests/contract_blackbox/test_s24_update_rollback.py::test_rollback_refuses_while_push[after_probe]|posix_pty process_rpc"
        "tests/contract_blackbox/test_s24_update_rollback.py::test_rollback_force_refuses_while_push[rollback]|posix_pty process_rpc"
        "tests/contract_blackbox/test_s24_update_rollback.py::test_rollback_force_refuses_while_push[update]|posix_pty process_rpc"
        "tests/contract_blackbox/test_s24_update_rollback.py::test_rollback_force_refuses_while_push[rollback-after-probe]|posix_pty process_rpc"
        "tests/contract_blackbox/test_s24_update_rollback.py::test_rollback_refuses_while_flashing|posix_pty process_rpc"
        "tests/contract_blackbox/test_s24_update_rollback.py::test_rollback_force_refuses_while_flashing[rollback]|posix_pty process_rpc"
        "tests/contract_blackbox/test_s24_update_rollback.py::test_rollback_force_refuses_while_flashing[update]|posix_pty process_rpc"
        "tests/contract_blackbox/test_s24_update_rollback.py::test_rollback_refuses_while_interactive_send|posix_pty process_rpc"
        "tests/contract_blackbox/test_s24_update_rollback.py::test_supervision_set_force_refuses_while_push|posix_pty process_rpc"
    )

    case "$base" in
        nice)
            shift
            while [[ "${1:-}" == -* ]]; do
                case "$1" in
                    -n|--adjustment) shift 2 ;;
                    *) shift ;;
                esac
            done
            [[ "$#" -gt 0 ]] && needs_ci_thin_pair "$@"
            return
            ;;
        env)
            shift
            while [[ -n "${1:-}" ]]; do
                case "$1" in
                    --) shift; break ;;
                    -i|--ignore-environment) shift ;;
                    -u|--unset) shift 2 ;;
                    --unset=*|[A-Za-z_][A-Za-z0-9_]*=*) shift ;;
                    *) break ;;
                esac
            done
            [[ "$#" -gt 0 ]] && needs_ci_thin_pair "$@"
            return
            ;;
        pytest|py.test) shift ;;
        python*)
            if [[ "${2:-}" != -m || "${3:-}" != pytest ]]; then
                return 1
            fi
            shift 3
            ;;
        *) return 1 ;;
    esac

    for value in "$@"; do
        case "$value" in
            --collect-only|--collectonly|--co|--help|-h|--version|--fixtures|--markers|--trace-config)
                return 1
                ;;
        esac
    done

    while [[ "$#" -gt 0 ]]; do
        value="$1"
        shift
        case "$value" in
            -m|--deselect|--ignore|--ignore-glob|-k|-c|-p|-o|--rootdir|--confcutdir|\
            --override-ini|--basetemp|--junitxml|--maxfail|--tb|--color|--capture|\
            --durations|--verbosity|--import-mode|--log-file|--log-level|--log-format|--log-date-format)
                [[ "$#" -gt 0 ]] || break
                case "$value" in
                    -m) marker_expression="$1" ;;
                    -k) keyword_expression="$1" ;;
                    --deselect) deselected+=("$1") ;;
                    --ignore|--ignore-glob) ignored+=("$1") ;;
                esac
                shift
                ;;
            --deselect=*) deselected+=("${value#*=}") ;;
            --ignore=*|--ignore-glob=*) ignored+=("${value#*=}") ;;
            -m=*) marker_expression="${value#*=}" ;;
            -k=*|--keyword=*) keyword_expression="${value#*=}" ;;
            --)
                selectors+=("$@")
                break
                ;;
            -*) ;;
            *) selectors+=("$value") ;;
        esac
    done

    case "$marker_expression" in
        memory_only|core_portable|windows_native|windows_com|physical_uart) return 1 ;;
    esac
    if [[ "$marker_expression" =~ ^[[:space:]]*not[[:space:]]+posix_only[[:space:]]*$ ]]; then
        return 1
    fi

    if [[ "${#selectors[@]}" -eq 0 ]]; then
        selectors=(".")
    fi

    normalize_path() {
        local path="${1//\\//}"
        if [[ "$path" != /* ]]; then
            path="$REPO_ROOT/$path"
        fi
        path="$(realpath -m -- "$path")"
        if [[ "$path" == "$REPO_ROOT" ]]; then
            printf '.\n'
        elif [[ "$path" == "$REPO_ROOT/"* ]]; then
            printf '%s\n' "${path#"$REPO_ROOT"/}"
        else
            printf '%s\n' "$path"
        fi
    }

    keyword_matches() {
        local expression="$1"
        local node_id="$2"
        local status
        [[ -z "$expression" ]] && return 0
        if python3 - "$expression" "$node_id" <<'PY' >/dev/null 2>&1
import sys
try:
    from _pytest.mark.expression import Expression
    expression = Expression.compile(sys.argv[1])
except Exception:
    # 讓 pytest 自己回報無效的 -k 語法；準備階段採保守策略。
    raise SystemExit(0)
searchable = sys.argv[2].lower()
raise SystemExit(0 if expression.evaluate(lambda term: term.lower() in searchable) else 1)
PY
        then
            return 0
        else
            status=$?
            [[ "$status" -eq 1 ]] && return 1
            return 0
        fi
    }

    marker_matches() {
        local expression="$1"
        local marker_names="$2"
        local status
        [[ -z "$expression" ]] && return 0
        if python3 - "$expression" "$marker_names" <<'PY' >/dev/null 2>&1
import sys
try:
    from _pytest.mark.expression import Expression
    expression = Expression.compile(sys.argv[1])
except Exception:
    # 讓 pytest 自己回報無效的 -m 語法；準備階段採保守策略。
    raise SystemExit(0)
markers = set(sys.argv[2].split())
raise SystemExit(0 if expression.evaluate(lambda term: term in markers) else 1)
PY
        then
            return 0
        else
            status=$?
            [[ "$status" -eq 1 ]] && return 1
            return 0
        fi
    }

    for pair_spec in "${pair_nodes[@]}"; do
        pair_node="${pair_spec%%|*}"
        pair_markers="${pair_spec#*|}"
        pair_file="${pair_node%%::*}"
        pair_test="${pair_node#*::}"
        selected=false
        filtered=false
        for selector in "${selectors[@]}"; do
            selector="${selector//\\//}"
            selector_node=""
            selector_path="$selector"
            if [[ "$selector" == *::* ]]; then
                selector_path="${selector%%::*}"
                selector_node="${selector#*::}"
            fi
            canonical_path="$(normalize_path "$selector_path")"
            if [[ "$canonical_path" == . || "$pair_file" == "$canonical_path"/* ]]; then
                selected=true
                break
            fi
            if [[ "$canonical_path" == "$pair_file" ]]; then
                if [[ -z "$selector_node" || "$pair_test" == "$selector_node"* || "$selector_node" == "$pair_test"* ]]; then
                    selected=true
                    break
                fi
            fi
        done
        if [[ "$selected" != true ]]; then
            continue
        fi

        pair_node="$pair_file::$pair_test"
        # 目標檔案都帶 posix_only，三檔中會用 pair 的節點也都帶 posix_pty。
        if ! keyword_matches "$keyword_expression" "$pair_node $pair_markers posix_only posix_pty"; then
            continue
        fi
        if ! marker_matches "$marker_expression" "$pair_markers posix_only posix_pty"; then
            continue
        fi
        for value in "${deselected[@]}"; do
            value="${value//\\//}"
            deselect_node=""
            deselect_path="$value"
            if [[ "$value" == *::* ]]; then
                deselect_path="${value%%::*}"
                deselect_node="${value#*::}"
            fi
            canonical_path="$(normalize_path "$deselect_path")"
            if [[ -z "$deselect_node" ]]; then
                if [[ "$pair_file" == "$canonical_path"/* || "$pair_file" == "$canonical_path" ]]; then
                    filtered=true
                    break
                fi
            elif [[ "$canonical_path" == "$pair_file" && "$pair_test" == "$deselect_node"* ]]; then
                filtered=true
                break
            fi
        done
        if [[ "$filtered" == true ]]; then
            continue
        fi
        for value in "${ignored[@]}"; do
            value="${value//\\//}"
            ignored_path="$(normalize_path "$value")"
            if [[ "$pair_file" == "$ignored_path" || "$pair_file" == "$ignored_path"/* || "$pair_file" == $ignored_path ]]; then
                filtered=true
                break
            fi
        done
        [[ "$filtered" != true ]] && return 0
    done
    return 1
}

# 只有實際執行會用到 0.4.1／目前版 pair 的 pytest 選取才建置。建置需寫 Cargo target，
# 故在 bwrap 將宿主根目錄唯讀化前完成。collect-only、完整排除的選取、
# 不相關命令及已由呼叫端提供 pair 均不觸發建置。
auto_pair_root=""
pair_parent=""

cleanup_auto_pair() {
    local runner_status=$?
    local report_source="$auto_pair_root/bundle-pair.json"
    local evidence_dir="${pair_parent%/sandbox-bundles}/sandbox-evidence"
    local evidence_path=""

    if [[ -f "$report_source" ]]; then
        mkdir -p "$evidence_dir"
        evidence_path="$(mktemp "$evidence_dir/run.XXXXXXXX.json")"
        python3 - "$report_source" "$evidence_path" "$runner_status" <<'PY'
import hashlib
import json
import sys
from pathlib import Path

source = Path(sys.argv[1])
destination = Path(sys.argv[2])
status = int(sys.argv[3])
raw = source.read_bytes()
pair = json.loads(raw)
report = {
    "test_exit_status": status,
    "bundle_pair_report_sha256": hashlib.sha256(raw).hexdigest(),
    "source_sha256": pair.get("source_sha256", {}),
    "bundle_manifest_sha256": {
        "old": pair.get("old", {}).get("manifest_sha256"),
        "new": pair.get("new", {}).get("manifest_sha256"),
    },
    "bundle_pair": pair,
}
destination.write_text(json.dumps(report, ensure_ascii=False, sort_keys=True) + "\n", encoding="utf-8")
PY
    fi

    if [[ "${SW_G5_KEEP_BUNDLE_PAIR:-}" == "1" ]]; then
        printf 'blackbox_sandbox: 保留 bundle pair=%s\n' "$auto_pair_root"
    else
        rm -rf -- "$auto_pair_root"
        printf 'blackbox_sandbox: 已清除本次自動建立的 bundle pair\n'
    fi
    if [[ -n "$evidence_path" ]]; then
        printf 'blackbox_sandbox: pair 執行摘要=%s\n' "$evidence_path"
    fi
    return 0
}

if [[ -z "${SW_G5_BUNDLE_OLD:-}" && -z "${SW_G5_BUNDLE_NEW:-}" ]]; then
    should_prepare=false
    if needs_ci_thin_pair "$@"; then
        should_prepare=true
    fi
    if [[ "$should_prepare" == true ]]; then
        target_dir="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
        target_dir="$(python3 -c 'import pathlib,sys; print(pathlib.Path(sys.argv[1]).resolve())' "$target_dir")"
        pair_parent="$target_dir/v051-ci-thin/sandbox-bundles"
        mkdir -p "$pair_parent"
        auto_pair_root="$(mktemp -d "$pair_parent/pair.XXXXXXXX")"
        trap cleanup_auto_pair EXIT
        python3 "$REPO_ROOT/tests/contract_blackbox/prepare_v051_ci_thin_bundles.py" \
            --out-root "$auto_pair_root"
        export SW_G5_BUNDLE_OLD="$auto_pair_root/bundle-old"
        export SW_G5_BUNDLE_NEW="$auto_pair_root/bundle-new"
        printf 'blackbox_sandbox: 預先準備 bundle pair old=%s new=%s\n' \
            "$SW_G5_BUNDLE_OLD" "$SW_G5_BUNDLE_NEW"
    fi
fi

# 記錄真正的外層 namespace，供 pidns_rig 與巢狀 A/B 核對；不得以旗標冒充已隔離。
# DNS 錯誤碼 oracle 需沿用宿主解析器；獨立網路會把 EAI_NONAME 改成 EAI_AGAIN。
outer_pidns="$(readlink /proc/self/ns/pid)"
bwrap --ro-bind / / --bind "$REPO_ROOT" "$REPO_ROOT" \
    --dev /dev --proc /proc --tmpfs /tmp --tmpfs /run \
    --unshare-pid --die-with-parent \
    --setenv SW_PIDNS_OUTER "$outer_pidns" \
    "${socket_args[@]}" --chdir "$REPO_ROOT" "$@"
