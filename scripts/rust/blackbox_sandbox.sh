#!/usr/bin/env bash
# 黑箱管理面測試的 Linux 入口：真實根目錄唯讀，只允許本 worktree 寫入。
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
socket_args=()
if [[ "${1:-}" == "--with-docker" ]]; then
    # 只供 CI 的 L1.5 測試明確啟用；預設不暴露宿主 Docker 或 systemd socket。
    if ! docker_socket="$(readlink -e /var/run/docker.sock)" || [[ ! -S "$docker_socket" ]]; then
        echo '缺少 Docker Unix socket，證據不足' >&2
        exit 3
    fi
    socket_args=(--ro-bind "$docker_socket" /run/docker.sock)
    shift
fi
if [[ "$#" -eq 0 ]]; then
    echo '用法：blackbox_sandbox.sh [--with-docker] <命令> [參數...]' >&2
    exit 2
fi

# test_cli_mgmt_update 需要 0.4.1／目前版成對 bundle。bundle 建置需要寫 Cargo target
# 與共用 Git worktree metadata，因此必須在 bwrap 將宿主根目錄唯讀化之前完成，並把路徑
# 明確傳入隔離測試。其他命令與已提供 bundle 的呼叫維持原樣。
if [[ -z "${SW_G5_BUNDLE_OLD:-}" && -z "${SW_G5_BUNDLE_NEW:-}" ]]; then
    needs_ci_thin_pair=false
    for arg in "$@"; do
        case "$arg" in
            *test_cli_mgmt_update.py*) needs_ci_thin_pair=true ;;
        esac
    done
    if [[ "$needs_ci_thin_pair" == true ]]; then
        target_dir="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
        target_dir="$(python3 -c 'import pathlib,sys; print(pathlib.Path(sys.argv[1]).resolve())' "$target_dir")"
        pair_parent="$target_dir/v051-ci-thin/sandbox-bundles"
        mkdir -p "$pair_parent"
        pair_root="$(mktemp -d "$pair_parent/pair.XXXXXXXX")"
        python3 "$REPO_ROOT/tests/contract_blackbox/prepare_v051_ci_thin_bundles.py" \
            --out-root "$pair_root"
        export SW_G5_BUNDLE_OLD="$pair_root/bundle-old"
        export SW_G5_BUNDLE_NEW="$pair_root/bundle-new"
        printf 'blackbox_sandbox: 預先準備 bundle pair old=%s new=%s\n' \
            "$SW_G5_BUNDLE_OLD" "$SW_G5_BUNDLE_NEW"
    fi
fi

# 記錄真正的外層 namespace，供 pidns_rig 與巢狀 A/B 核對；不得以旗標冒充已隔離。
# DNS 錯誤碼 oracle 需沿用宿主解析器；獨立網路會把 EAI_NONAME 改成 EAI_AGAIN。
outer_pidns="$(readlink /proc/self/ns/pid)"
exec bwrap --ro-bind / / --bind "$REPO_ROOT" "$REPO_ROOT" \
    --dev /dev --proc /proc --tmpfs /tmp --tmpfs /run \
    --unshare-pid --die-with-parent \
    --setenv SW_PIDNS_OUTER "$outer_pidns" \
    "${socket_args[@]}" --chdir "$REPO_ROOT" "$@"
