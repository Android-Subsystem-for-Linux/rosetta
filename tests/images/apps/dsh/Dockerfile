ARG BASE_IMAGE=node:24-trixie-slim
FROM ${BASE_IMAGE}

ENV DEBIAN_FRONTEND=noninteractive \
    LANG=C.UTF-8 \
    LC_ALL=C.UTF-8

RUN apt-get update && apt-get install -y --no-install-recommends \
    bubblewrap \
    ca-certificates \
    curl \
    git \
    iproute2 \
    locales \
    procps \
    python3 \
    ripgrep \
    sudo \
    && rm -rf /var/lib/apt/lists/*

ARG DSH_VERSION=latest
ARG NPM_REGISTRY=https://registry.npmjs.org

RUN npm install -g --no-audit --no-fund --registry="${NPM_REGISTRY}" \
    "@deepseek-ai/dsh@${DSH_VERSION}" \
    pnpm \
    && npm cache clean --force

RUN (userdel -r node 2>/dev/null || true) \
    && (groupdel node 2>/dev/null || true) \
    && groupadd -g 1000 user \
    && useradd -m -u 1000 -g 1000 -s /bin/bash user \
    && printf 'user ALL=(ALL) NOPASSWD:ALL\n' > /etc/sudoers.d/user \
    && chmod 0440 /etc/sudoers.d/user \
    && mkdir -p /home/user/.dsh /workspace \
    && chown -R 1000:1000 /home/user /workspace

RUN install -m 0755 /dev/stdin /usr/local/bin/start-dsh <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

detect_bind_host() {
    ip -4 -o addr show scope global 2>/dev/null \
        | awk '{split($4, a, "/"); print a[1]; exit}'
}

export HOME="${HOME:-/home/user}"
export DSH_HOME="${DSH_HOME:-/home/user/.dsh}"

if [[ "$(id -u)" -eq 0 ]]; then
    mkdir -p "${DSH_HOME}" /workspace
    chown 1000:1000 "${HOME}" "${DSH_HOME}" /workspace
    export USER=user LOGNAME=user
    exec setpriv --reuid=1000 --regid=1000 --init-groups "$0" "$@"
fi

HOST="${DSH_HOST:-$(detect_bind_host || true)}"
HOST="${HOST:-127.0.0.1}"
PORT="${DSH_PORT:-3080}"

if [[ -n "${SSL_CERT_FILE:-}" && -r "${SSL_CERT_FILE}" && -z "${NODE_EXTRA_CA_CERTS:-}" ]]; then
    export NODE_EXTRA_CA_CERTS="${SSL_CERT_FILE}"
fi

args=(--profile web --no-open --host "${HOST}" --port "${PORT}")

if [[ -n "${DSH_PUBLIC_URL:-}" ]]; then
    args+=(--public-url "${DSH_PUBLIC_URL}")
fi

if [[ -n "${DSH_TRUSTED_HOSTS:-}" ]]; then
    IFS=', ' read -r -a trusted_hosts <<< "${DSH_TRUSTED_HOSTS}"
    for authority in "${trusted_hosts[@]}"; do
        [[ -n "${authority}" ]] && args+=(--trusted-host "${authority}")
    done
fi

if [[ -n "${DSH_TLS_CERT:-}" || -n "${DSH_TLS_KEY:-}" ]]; then
    args+=(--tls-cert "${DSH_TLS_CERT:-}" --tls-key "${DSH_TLS_KEY:-}")
fi

exec dsh "${args[@]}" "$@"
EOF

WORKDIR /workspace

ENV HOME=/home/user \
    DSH_HOME=/home/user/.dsh \
    DSH_PORT=3080

EXPOSE 3080

LABEL dev.asl.allow-suid="true"

ENTRYPOINT []
CMD ["/usr/local/bin/start-dsh"]
