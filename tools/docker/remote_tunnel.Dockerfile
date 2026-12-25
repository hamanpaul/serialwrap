# v0.5.3 A6 第二段：rm-topo 候選驗證用容器映像（glibc 2.39／Python 3.12.3）。
# 基底以 digest 固定 ubuntu:24.04，供 0.5.2+ Rust 候選安裝包掛載至 /opt/sw-bundle 執行五支隧道拓樸。
FROM ubuntu:24.04@sha256:68ee22004a9109b44973313b02ff7b1de250f1de0f5ecb628d73f579aaff33ac

ENV DEBIAN_FRONTEND=noninteractive \
    PYTHONUNBUFFERED=1 \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONPATH=/opt/serialwrap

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
       autossh \
       bash \
       iproute2 \
       jq \
       minicom \
       openssh-client \
       openssh-server \
       procps \
       python3 \
       python3-yaml \
       socat \
    && apt-get clean \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /opt/serialwrap
COPY . /opt/serialwrap

# 建立 tester（容器間免密 ssh）與 otheruser（trust-boundary 斷言⑥）；透過 getent 取家目錄，不寫死路徑。
RUN useradd -m -s /bin/bash tester \
    && useradd -m -s /bin/bash otheruser \
    && passwd -d tester \
    && passwd -d otheruser \
    && th="$(getent passwd tester | cut -d: -f6)" \
    && mkdir -p "$th/.ssh" "$th/.sw-relay" \
    && ssh-keygen -q -t ed25519 -N "" -f "$th/.ssh/id_ed25519" -C serialwrap-remote-tunnel-test \
    && cp "$th/.ssh/id_ed25519.pub" "$th/.ssh/authorized_keys" \
    && chmod 700 "$th/.ssh" "$th/.sw-relay" \
    && chmod 600 "$th/.ssh/authorized_keys" "$th/.ssh/id_ed25519" \
    && chmod 644 "$th/.ssh/id_ed25519.pub" \
    && printf 'Host *\n    StrictHostKeyChecking no\n    UserKnownHostsFile /dev/null\n    LogLevel ERROR\n' \
       > "$th/.ssh/config" \
    && chmod 600 "$th/.ssh/config" \
    && chown -R tester:tester "$th" \
    && ssh-keygen -A

RUN sed -i \
      -e 's/^#\?GatewayPorts.*/GatewayPorts no/' \
      -e 's/^#\?PasswordAuthentication.*/PasswordAuthentication no/' \
      -e 's/^#\?PermitRootLogin.*/PermitRootLogin no/' \
      -e 's/^#\?PubkeyAuthentication.*/PubkeyAuthentication yes/' \
      -e 's/^#\?AllowTcpForwarding.*/AllowTcpForwarding yes/' \
      /etc/ssh/sshd_config \
    && grep -q '^GatewayPorts' /etc/ssh/sshd_config || echo 'GatewayPorts no' >> /etc/ssh/sshd_config \
    && grep -q '^PubkeyAuthentication' /etc/ssh/sshd_config || echo 'PubkeyAuthentication yes' >> /etc/ssh/sshd_config \
    && grep -q '^AllowTcpForwarding' /etc/ssh/sshd_config || echo 'AllowTcpForwarding yes' >> /etc/ssh/sshd_config \
    && grep -q '^UsePAM' /etc/ssh/sshd_config && sed -i 's/^UsePAM.*/UsePAM no/' /etc/ssh/sshd_config || echo 'UsePAM no' >> /etc/ssh/sshd_config \
    && sed 's/^GatewayPorts no/GatewayPorts yes/' /etc/ssh/sshd_config > /etc/ssh/sshd_config.gwyes

CMD ["bash"]
