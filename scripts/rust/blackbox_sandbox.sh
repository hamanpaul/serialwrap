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

CI_THIN_COLLECT_COMMAND=()
CI_THIN_COLLECT_ENV=()
CI_THIN_COLLECT_SAW_ENV=false

build_pytest_collect_invocation() {
    [[ "$#" -gt 0 ]] || return 1
    local base="${1##*/}"
    local -a wrapper=() separator=()
    case "$base" in
        nice)
            wrapper=("$1")
            shift
            while [[ "${1:-}" == -* ]]; do
                case "$1" in
                    -n|--adjustment)
                        [[ "$#" -ge 2 ]] || return 1
                        wrapper+=("$1" "$2")
                        shift 2
                        ;;
                    --)
                        wrapper+=("$1")
                        shift
                        break
                        ;;
                    *)
                        wrapper+=("$1")
                        shift
                        ;;
                esac
            done
            build_pytest_collect_invocation "$@" || return 1
            CI_THIN_COLLECT_COMMAND=(
                "${wrapper[@]}"
                "${CI_THIN_COLLECT_COMMAND[@]}"
            )
            ;;
        env)
            wrapper=("$1")
            shift
            while [[ "$#" -gt 0 ]]; do
                case "$1" in
                    -i|--ignore-environment|-0|--null)
                        wrapper+=("$1")
                        shift
                        ;;
                    -u|--unset|-C|--chdir|-a|--argv0)
                        [[ "$#" -ge 2 ]] || return 1
                        wrapper+=("$1" "$2")
                        shift 2
                        ;;
                    --unset=*|--chdir=*|--argv0=*)
                        wrapper+=("$1")
                        shift
                        ;;
                    --)
                        separator=("$1")
                        shift
                        break
                        ;;
                    [A-Za-z_][A-Za-z0-9_]*=*)
                        wrapper+=("$1")
                        shift
                        ;;
                    *) break ;;
                esac
            done
            build_pytest_collect_invocation "$@" || return 1
            CI_THIN_COLLECT_COMMAND=(
                "${wrapper[@]}"
                "${CI_THIN_COLLECT_ENV[@]}"
                "${separator[@]}"
                "${CI_THIN_COLLECT_COMMAND[@]}"
            )
            CI_THIN_COLLECT_SAW_ENV=true
            ;;
        pytest|py.test)
            CI_THIN_COLLECT_COMMAND=(
                "$1"
                --collect-only
                -p no:cacheprovider
                -p ci_thin_bundle_pair_plugin
                "${@:2}"
            )
            ;;
        python*)
            [[ "${2:-}" == -m && "${3:-}" == pytest ]] || return 1
            CI_THIN_COLLECT_COMMAND=(
                "$1"
                -m pytest
                --collect-only
                -p no:cacheprovider
                -p ci_thin_bundle_pair_plugin
                "${@:4}"
            )
            ;;
        *)
            return 1
            ;;
    esac
}

user_requested_collect_only() {
    local arg
    for arg in "$@"; do
        case "$arg" in
            --collect-only|--collectonly|--co) return 0 ;;
        esac
    done
    case " ${PYTEST_ADDOPTS:-} " in
        *" --collect-only "*|*" --collectonly "*|*" --co "*) return 0 ;;
    esac
    return 1
}

needs_ci_thin_pair() {
    local probe_dir report decision
    if user_requested_collect_only "$@"; then
        return 1
    fi

    probe_dir="$(mktemp -d "${TMPDIR:-/tmp}/sw-ci-pair.XXXXXXXX")"
    report="$probe_dir/bundle-pair-collection.json"
    mkdir -p \
        "$probe_dir/home" \
        "$probe_dir/xdg-config" \
        "$probe_dir/xdg-state" \
        "$probe_dir/xdg-cache" \
        "$probe_dir/outputs"
    CI_THIN_COLLECT_COMMAND=()
    CI_THIN_COLLECT_ENV=(
        "HOME=$probe_dir/home"
        "XDG_CONFIG_HOME=$probe_dir/xdg-config"
        "XDG_STATE_HOME=$probe_dir/xdg-state"
        "XDG_CACHE_HOME=$probe_dir/xdg-cache"
        "PYTHONPATH=$REPO_ROOT/scripts/rust${PYTHONPATH:+:$PYTHONPATH}"
        "SW_CI_THIN_BUNDLE_PAIR_REPORT=$report"
        "SW_CI_THIN_BUNDLE_PAIR_OUTPUT_DIR=$probe_dir/outputs"
        "SW_RESOURCE_REPORT=$probe_dir/outputs/resource-report.json"
        "COVERAGE_FILE=$probe_dir/outputs/.coverage"
        "SERIALWRAP_COVERAGE_RUN_DIR=$probe_dir/outputs/contract-coverage"
    )
    CI_THIN_COLLECT_SAW_ENV=false
    if ! build_pytest_collect_invocation "$@"; then
        rm -rf -- "$probe_dir"
        return 1
    fi
    if [[ "$CI_THIN_COLLECT_SAW_ENV" == false ]]; then
        CI_THIN_COLLECT_COMMAND=(
            env
            "${CI_THIN_COLLECT_ENV[@]}"
            "${CI_THIN_COLLECT_COMMAND[@]}"
        )
    fi
    if ! (
        cd "$REPO_ROOT"
        "${CI_THIN_COLLECT_COMMAND[@]}"
    ) >"$probe_dir/pytest.stdout" 2>"$probe_dir/pytest.stderr"; then
        rm -rf -- "$probe_dir"
        return 1
    fi

    decision="no"
    if python3 - "$report" >"$probe_dir/decision" 2>"$probe_dir/decision.stderr" <<'PY'
import json
import sys
from pathlib import Path

report = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
if report.get("required") is True:
    print("yes")
PY
    then
        decision="$(cat "$probe_dir/decision")"
    fi
    rm -rf -- "$probe_dir"
    [[ "$decision" == yes ]]
}

# 只由 pytest 的實際收集結果判斷 pair 需求。收集不執行 fixture、不進 Cargo，
# 也不要求工作樹乾淨；收集錯誤交回原本的 pytest 命令由它回報。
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

should_prepare=false
if [[ -z "${SW_G5_BUNDLE_OLD:-}" && -z "${SW_G5_BUNDLE_NEW:-}" ]] \
    && needs_ci_thin_pair "$@"; then
    should_prepare=true
fi
prepare_label=no
if [[ "$should_prepare" == true ]]; then
    prepare_label=yes
fi
printf 'blackbox_sandbox: prepare=%s\n' "$prepare_label"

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

# 記錄真正的外層 namespace，供 pidns_rig 與巢狀 A/B 核對；不得以旗標冒充已隔離。
# DNS 錯誤碼 oracle 需沿用宿主解析器；獨立網路會把 EAI_NONAME 改成 EAI_AGAIN。
outer_pidns="$(readlink /proc/self/ns/pid)"
bwrap --ro-bind / / --bind "$REPO_ROOT" "$REPO_ROOT" \
    --dev /dev --proc /proc --tmpfs /tmp --tmpfs /run \
    --unshare-pid --die-with-parent \
    --setenv SW_PIDNS_OUTER "$outer_pidns" \
    "${socket_args[@]}" --chdir "$REPO_ROOT" "$@"
