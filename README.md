# Rosetta

在普通 Android 应用里运行 Linux 容器：arm64 和 x86_64 的 Linux 程序都能直接运行，不需要 root、硬件虚拟化或修改系统。

| 能做什么 | 怎样做到 |
|---|---|
| 运行原版 arm64 Linux 程序 | gVisor 的 Sentry 提供 Linux 内核语义；Rust 写的 DBT（shim）在普通应用进程里执行 guest 指令 |
| 运行原版 x86_64 Linux 程序 | xta64：Box64 的装载、动态链接与库包装层加上 shim 的 x64 前端；不使用 Box64 的 dynarec |
| 从 Mac 管理容器 | `runsc` 命令行（OCI bundle，`run`/`exec`/`kill`/`list` 等）经 adb 连接设备 |
| 保存文件元数据 | appfs 在 App 私有目录上提供 guest 的属主、权限、扩展属性和硬链接语义 |

## 工作原理

```mermaid
flowchart LR
    CLI["Mac runsc"] <-->|"adb / gRPC"| Edge["Provider<br/>:supervisor"]
    Edge -->|"公开 AIDL"| Sup["Supervisor<br/>唯一前台服务"]
    Sup --> S["sentry Worker<br/>gVisor 内核 + appfs"]
    S <-->|"上游 systrap 共享内存"| E["executor Worker ×N<br/>shim DBT"]
```

每个容器有一个 sentry 进程运行 gVisor 内核；guest 的每个地址空间对应一个 executor 进程，shim 在其中翻译并执行 guest 代码，把系统调用、缺页和信号交回 Sentry。所有进程都是 Android 管理的普通 Service 进程，共用应用 UID。详见[总体架构](docs/architecture/overview.md)。

## 现状

| 方面 | 当前结果 | 详情 |
|---|---|---|
| arm64 正确性 | gVisor 原版 256 个系统调用测试目标通过 252 个，相对历史通过集合零回退 | [验收结果](docs/results/acceptance.md) |
| x86_64 正确性 | Box64 官方 34 项测试在真机 APK 中全部通过 | [验收结果](docs/results/acceptance.md#box64-官方测试) |
| 计算性能 | 纯计算接近原生；LuaJIT 程序 A64 约为原生的 1.5–1.6 倍，x64 为原版 Box64 的 1.15–1.9 倍 | [分层成本](docs/results/shim.md) |
| 系统调用 | getpid 往返约 1.9 µs（原生 0.13 µs） | [分层成本](docs/results/shim.md#系统调用层) |
| 文件元数据 | stat、open 等比原生慢约两个数量级；数据读写接近一次系统调用往返 | [宿主文件系统成本](docs/results/filesystem.md) |
| 限制 | 只支持 4 KiB 页设备；不做 TTY 降级；fork 密集负载受进程出生成本限制 | [已知限制](docs/architecture/overview.md#已知限制) |

## 快速开始

```sh
git clone --recursive <仓库地址> && cd rosetta
./gradlew :app:assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
adb shell cmd package compile -m speed -f com.github.rosetta.app
(cd core && go build -o ../tests/build/runsc ./cmd/runsc)
tests/build/runsc run --bundle <本机 OCI bundle 目录> <容器名>
```

rootfs 的准备、bundle 的写法、x86_64 程序与常见问题见[运行容器](docs/guide/running.md)；工具链见[构建](docs/development/building.md)。

## 文档

[文档目录](docs/README.md) 按使用、架构、组件、开发和结果分类。协作规则见 [AGENTS.md](AGENTS.md)。

## 许可证

本仓库以 [GPL-3.0](LICENSE) 发布。gVisor 与 systrap 副本保留 Apache-2.0 版权头，Corrosion 保留 MIT 许可证；第三方源码不手工格式化或改写。
