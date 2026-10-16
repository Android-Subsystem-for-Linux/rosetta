# Rosetta

在普通 Android 应用里运行 arm64 Linux 容器，不需要宿主 root、硬件虚拟化或系统修改。

- Linux 内核语义来自 gVisor Sentry。
- guest 指令由纯 Rust DBT（a64shim）执行；多数 arm64 指令直接发射，地址、TLS 和 syscall 按 guest 语义虚拟化。
- Supervisor 以纯 Kotlin 管理普通 Worker；sentry、gofer、executor 各占一个固定角色进程。

```mermaid
flowchart LR
    CLI["Mac runsc CLI"] <-->|"adb content / gRPC"| Edge["workers Provider<br/>:supervisor"]
    Edge -->|"公开 AIDL"| Sup["Supervisor<br/>Kotlin / 唯一 FGS"]
    Sup --> S["sentry<br/>Go / gVisor"]
    S <-->|LISAFS| G["gofer<br/>Go"]
    S <-->|"systrap + D-Bus"| E["executor ×N<br/>Rust DBT"]
```

## 当前验收

- ARM64：API36、4 KiB、原版 256 目标通过 252 个，零新增回归、零超时；结果绑定的 debug 产物与已知限制见[统一验收](docs/development/validation.md)。
- x64 验收使用[Box64 官方测试集](docs/development/x64-validation.md)，gVisor x64 baseline 只保留为主动诊断能力。
- 真机测量按产物与负载单独记录：[ARM64 性能与成本](docs/dbt/performance.md)、[Box64 / x64 性能](docs/dbt/x64-performance.md)。
- compileSdk / targetSdk 37，minSdk 26；当前验收 arm64 guest、4 KiB 页。

## 快速开始

```sh
git clone --recursive <仓库地址> && cd rosetta
./gradlew :app:assembleDebug
adb install app/build/outputs/apk/debug/app-debug.apk
adb shell cmd package compile -m speed -f com.github.rosetta.app

(cd core && go build -o ../tests/build/runsc ./cmd/runsc)
ANDROID_SERIAL=<设备> tests/build/runsc -network none run --bundle <本机 OCI bundle 目录> <容器名>
```

rootfs 由调用方事先准备，放在 Android App 可访问的目录，例如 `/data/user/0/com.github.rosetta.app/files/...`；本机 OCI 的 root.path 指向该设备目录。[a64bench](tests/bench/a64bench/run_device.py) 提供布置与运行示例。[CLI 接入](docs/ipc/runsc-grpc.md)说明内部就绪检查与 stdio。正在运行容器或 baseline 时不要安装 APK。

## 文档

[文档目录](docs/README.md) 按架构、Worker、DBT、IPC、存储和开发分类。建议从[总体架构](docs/architecture/overview.md)开始；模块职责见[模块与 KSP](docs/architecture/modules.md)，环境与命令见[构建](docs/development/building.md)。

## 许可证

本仓库以 [GPL-3.0](LICENSE) 发布。gVisor 与 systrap 副本保留 Apache-2.0 版权头，Corrosion 保留 MIT 许可证；第三方源码不手工格式化或改写。
