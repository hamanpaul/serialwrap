# v0.5.3 A6 第二段：可重複執行的容器假板 TestPilot 驗證映像。
# 基底固定為 ubuntu:24.04 index digest（glibc 2.39、Python 3.12.3，與 0.5.2+ Rust bundle 相容）。
# 不預裝 serialwrap 主套件，避免映像 PATH 上出現第二份 CLI／daemon 繞過 C8 候選核對；
# 受測候選包一律於執行期以唯讀掛載至 /opt/sw-bundle。
FROM ubuntu:24.04@sha256:68ee22004a9109b44973313b02ff7b1de250f1de0f5ecb628d73f579aaff33ac

ARG TESTPILOT_WHEEL_URL="https://github.com/hamanpaul/testpilot-core/releases/download/v1.0.0/testpilot_core-1.0.0-py3-none-any.whl"
ARG TESTPILOT_WHEEL_SHA256="06eac66753fccbe0e22dc2b06459c0c2b444ede9253d59a077fc68bd1435233a"

ENV DEBIAN_FRONTEND=noninteractive \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    LANG=C.UTF-8 \
    LC_ALL=C.UTF-8

# Ubuntu base 沒有 CA bundle；首次安裝 CA 套件時仍由 APT 驗證簽署的 Release metadata，完成後恢復 HTTPS 憑證鏈驗證。
RUN printf 'Acquire::https::Verify-Peer "false";\n' > /etc/apt/apt.conf.d/99bootstrap-no-ca \
    && sed -i \
       -e 's|http://archive.ubuntu.com/ubuntu|https://archive.ubuntu.com/ubuntu|g' \
       -e 's|http://security.ubuntu.com/ubuntu|https://security.ubuntu.com/ubuntu|g' \
       /etc/apt/sources.list.d/ubuntu.sources \
    && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm /etc/apt/apt.conf.d/99bootstrap-no-ca \
    && apt-get update \
    && apt-get install -y --no-install-recommends \
       bash \
       busybox-static \
       coreutils \
       curl \
       gawk \
       git \
       iproute2 \
       jq \
       minicom \
       openssl \
       procps \
       python3 \
       python3-pip \
       python3-venv \
       python3-yaml \
       tmux \
       util-linux \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*

# 非 root 測試使用者（加入 dialout 群組；非 root 才不會繞過 TIOCEXCL，且 doctor dialout 檢查為綠）。
# 家目錄設於 /var/lib/swtest，避免任何固定本機家目錄樣式。
RUN if getent passwd 1000 >/dev/null; then userdel -r "$(getent passwd 1000 | cut -d: -f1)"; fi \
    && useradd --create-home --home-dir /var/lib/swtest --uid 1000 --shell /bin/bash --groups dialout swtest \
    && mkdir -p /var/lib/swtest/.config /var/lib/swtest/.local/state /var/lib/swtest/.local/share /var/lib/swtest/b-log \
    && chown -R swtest:swtest /var/lib/swtest

# 以 SHA-256 釘住 testpilot-core 1.0.0 release wheel 安裝到獨立 venv（絕不裝入 serialwrap）。
RUN python3 -m venv --system-site-packages /opt/tp-venv \
    && curl -fsSL -o /tmp/testpilot_core-1.0.0-py3-none-any.whl "${TESTPILOT_WHEEL_URL}" \
    && printf '%s  %s\n' "${TESTPILOT_WHEEL_SHA256}" "/tmp/testpilot_core-1.0.0-py3-none-any.whl" | sha256sum -c - \
    && /opt/tp-venv/bin/pip install --no-cache-dir --disable-pip-version-check \
       pytest==9.0.3 PyYAML==6.0.3 jsonschema==4.10.3 pyserial==3.5 /tmp/testpilot_core-1.0.0-py3-none-any.whl \
    && rm -f /tmp/testpilot_core-1.0.0-py3-none-any.whl \
    && /opt/tp-venv/bin/python -c 'import importlib.metadata as m; assert m.version("testpilot-core") == "1.0.0"'

WORKDIR /opt/serialwrap
COPY . /opt/serialwrap

# 只可編輯安裝兩個 TestPilot plugin，不安裝 serialwrap 主套件。
RUN /opt/tp-venv/bin/pip install --no-cache-dir --disable-pip-version-check --no-deps \
       -e /opt/serialwrap/reliability \
       -e /opt/serialwrap/regression \
    && install -d /opt/sw-tools \
    && install -m 0755 /opt/serialwrap/sw_core/assets/tools/minicom_router.sh /opt/sw-tools/serialwrap-minicom \
    && install -m 0755 /opt/serialwrap/sw_core/assets/tools/minicom-broker.sh /opt/sw-tools/serialwrap-minicom-broker \
    && install -m 0755 /opt/serialwrap/sw_core/assets/tools/minicom-raw.sh /opt/sw-tools/serialwrap-minicom-raw \
    && chmod -R a+rX /opt/serialwrap /opt/tp-venv /opt/sw-tools

# 確認映像內不存在任何 serialwrap／serialwrapd 執行檔（防止繞過 C8 候選核對）。
RUN ! command -v serialwrap >/dev/null 2>&1 \
    && ! command -v serialwrapd >/dev/null 2>&1

ENTRYPOINT ["/bin/bash", "-c", "set -euo pipefail; mkdir -p /dev/serial/by-id; chown swtest:dialout /dev/serial/by-id; chmod 0775 /dev/serial/by-id; exec setpriv --reuid=swtest --regid=swtest --init-groups /opt/tp-venv/bin/python /opt/serialwrap/scripts/docker/run_testpilot_container.py \"$@\"", "--"]
