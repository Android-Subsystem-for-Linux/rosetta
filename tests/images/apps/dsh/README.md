# DeepSeek Harness (`dsh`) Web UI 容器镜像

本目录维护在 Rosetta 中运行 [`@deepseek-ai/dsh`](https://github.com/deepseek-ai/deepseek-harness) Web UI 的参考镜像，基于官方 `node:24-trixie-slim` 预装 `dsh`、`pnpm`、`git`、`ripgrep`、`python3`、`bubblewrap` 与统一启动脚本 `/usr/local/bin/start-dsh`。镜像以 UID 1000（`user`）运行，默认工作区为 `/workspace`，状态目录为 `/home/user/.dsh`。

## 构建镜像

```sh
# 默认使用上游 Docker Hub 与 npm 官方源
docker --context asl build -t rosetta-dsh:latest tests/images/apps/dsh

# 需要通过镜像源加速时，先拉取基础镜像并覆盖 npm 镜像源
docker --context asl pull docker.m.daocloud.io/library/node:24-trixie-slim
docker --context asl tag docker.m.daocloud.io/library/node:24-trixie-slim node:24-trixie-slim
docker --context asl build -t rosetta-dsh:latest \
    --build-arg NPM_REGISTRY=https://registry.npmmirror.com \
    --build-arg DSH_VERSION=latest \
    tests/images/apps/dsh
```

## 运行与局域网访问

`dsh --profile web` 出于安全边界拒绝绑定 `0.0.0.0` 通配地址，并启用了 Host/Origin 信任栅栏；同时 Rosetta 内置引擎默认只将未指定监听地址的 `-p` 绑定在 `127.0.0.1`。`start-dsh` 默认自动探测容器的首个非回环 IPv4 地址（网桥模式下为 `eth0` 的 `172.17.0.x`，`--network host` 模式下为设备 Wi-Fi IP），并在启动期自动修正挂载卷归属后降权至 UID 1000（`user`）运行：

```sh
PHONE_LAN_IP=<手机局域网 IP，例如 192.168.31.109>

# 方式一：默认 bridge + 显式 0.0.0.0 端口发布（推荐，本机 127.0.0.1 与局域网均可访问）
docker --context asl run -d \
    --name rosetta-dsh \
    --restart unless-stopped \
    -p 0.0.0.0:3080:3080 \
    -v dsh-data:/home/user/.dsh \
    -v dsh-workspace:/workspace \
    -e DSH_PUBLIC_URL="http://${PHONE_LAN_IP}:3080/" \
    -e DSH_TRUSTED_HOSTS="${PHONE_LAN_IP}" \
    rosetta-dsh:latest

# 查看带启动 token 的局域网登录地址
docker --context asl logs rosetta-dsh
```

也可以使用 `--network host` 直接绑定手机当前 Wi-Fi IP（无需端口发布和 `DSH_TRUSTED_HOSTS`）：

```sh
docker --context asl run -d \
    --name rosetta-dsh \
    --network host \
    -v dsh-data:/home/user/.dsh \
    -v dsh-workspace:/workspace \
    rosetta-dsh:latest
```

## 环境变量

| 变量 | 默认值 | 说明 |
|---|---|---|
| `DSH_HOST` | 自动探测首个全局 IPv4（回退 `127.0.0.1`） | 传给 `dsh --host` 的具体绑定 IP（禁止 `0.0.0.0`） |
| `DSH_PORT` | `3080` | 监听端口（Android 普通 App 需 `>= 1024`） |
| `DSH_PUBLIC_URL` | 未设置 | 传给 `dsh --public-url` 的外部访问根 URL，决定启动日志输出的登录链接 |
| `DSH_TRUSTED_HOSTS` | 未设置 | 逗号或空格分隔的额外信任 authority（如 `192.168.31.109`），逐项展开为 `--trusted-host` |
| `DSH_TLS_CERT` / `DSH_TLS_KEY` | 未设置 | 成对传入时直接以原生 HTTPS 启动监听器 |
| `DEEPSEEK_API_KEY` | 未设置 | 可选预置 DeepSeek API 密钥（也可在 Web UI「设置 → 模型」中配置） |
