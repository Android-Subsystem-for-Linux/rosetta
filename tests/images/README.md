# 测试与参考容器镜像（`tests/images/`）

本目录集中维护全部用于功能验收、真机演示与端到端测试的 `Dockerfile` 及构建上下文，按负载层次分为三类，不参与 Bazel 产品包打包（Bazel RBE 基础设施镜像保留在 `bazel/platforms/`，C/Win32 探针源码保留在对应 `tests/<suite>/` 目录）。

## 目录分层

```text
tests/images/
├── desktop/                 # 原生 Wayland 桌面镜像（独占 DRM/KMS + GPU + 音频）
│   ├── phosh/               # Phosh（phoc / wlroots / Xwayland，Debian Trixie ARM64）
│   └── plasma-mobile/       # Plasma Mobile（KWin 6 Wayland / Xwayland，Debian Trixie ARM64）
├── compat/                  # 跨平台与兼容层镜像
│   └── wine/                # 原生 ARM64 Wine 11（Hangover + Mono + Gecko + DXVK + VKD3D-Proton）
└── apps/                    # 真实应用与服务镜像
    └── dsh/                 # DeepSeek Harness (dsh) Web UI 与 Agent 运行环境
```

## 快速构建索引

| 层次 | 镜像目录 | 推荐标签 | 依赖 `dev.asl.*` 标签 | 构建命令 |
|---|---|---|---|---|
| 桌面 | [`desktop/phosh`](desktop/phosh/Dockerfile) | `rosetta-phosh:trixie` | `graphics`, `audio`, `allow-suid`（已内置） | `docker --context asl build -t rosetta-phosh:trixie tests/images/desktop/phosh` |
| 桌面 | [`desktop/plasma-mobile`](desktop/plasma-mobile/Dockerfile) | `rosetta-plasma-mobile:trixie` | `graphics`, `audio`, `allow-suid`（已内置） | `docker --context asl build -t rosetta-plasma-mobile:trixie tests/images/desktop/plasma-mobile` |
| 兼容层 | [`compat/wine`](compat/wine/README.md) | `rosetta-wine:latest` | `graphics`, `audio`, `allow-suid`（已内置） | `docker --context asl build -t rosetta-wine:latest tests/images/compat/wine` |
| 应用 | [`apps/dsh`](apps/dsh/README.md) | `rosetta-dsh:latest` | `allow-suid`（已内置） | `docker --context asl build -t rosetta-dsh:latest tests/images/apps/dsh` |

> 使用宿主机 `docker --context asl` 前，先运行 `devtools --device <序列号> docker` 建立引擎隧道；完整操作见[快速上手](../../docs/guide/running.md)与[测试与工具索引](../../docs/testing/overview.md)。
