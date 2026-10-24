# Rosetta

在普通 Android 应用里运行 arm64 Linux 容器，不需要宿主 root、硬件虚拟化或系统修改。

- Linux 内核语义来自 gVisor Sentry。
- guest 指令由纯 Rust DBT 执行：多数 arm64 指令直接发射，地址、TLS 和 syscall 按 guest 语义虚拟化；现行 a64shim 产品的 x86_64 路径使用原版 Box64，新 shim 的 x64 前端独立译码，不依赖 Box64。
- Supervisor 以纯 Kotlin 管理普通 Worker；sentry、gofer、executor 各占一个固定角色进程。

```mermaid
flowchart LR
    CLI["Mac runsc CLI"] <-->|"adb content / gRPC"| Edge["workers Provider<br/>:supervisor"]
    Edge -->|"公开 AIDL"| Sup["Supervisor<br/>Kotlin / 唯一 FGS"]
    Sup --> S["sentry<br/>Go / gVisor"]
    S <-->|LISAFS| G["gofer<br/>Go"]
    S <-->|"systrap + D-Bus"| E["executor ×N<br/>Rust DBT"]
```

## 状态

- 产品执行端正从旧模块 `a64shim/` 切换到新模块 `shim/`；APK 切换落地前仍使用 a64shim，见[执行端](docs/architecture/overview.md#执行端)。
- 验收结果见[验收结果](docs/results/acceptance.md)，shim 的性能见[分层成本](docs/results/shim.md)。

## 快速开始

```sh
git clone --recursive <仓库地址> && cd rosetta
./gradlew :app:assembleDebug
adb install app/build/outputs/apk/debug/app-debug.apk
adb shell cmd package compile -m speed -f com.github.rosetta.app

(cd core && go build -o ../tests/build/runsc ./cmd/runsc)
ANDROID_SERIAL=<设备> tests/build/runsc -network none run --bundle <本机 OCI bundle 目录> <容器名>
```

rootfs 由调用方事先准备，放在 Android App 可访问的目录，例如 `/data/user/0/com.github.rosetta.app/files/...`；本机 OCI 的 root.path 指向该设备目录。[a64bench](tests/bench/a64bench/run_device.py) 提供布置与运行示例。[CLI 接入](docs/ipc/runsc-grpc.md)说明内部就绪检查与 stdio；设备操作规则见[测试](docs/development/testing.md#设备规则)。

## 文档

[文档目录](docs/README.md) 按架构、Worker、接口、内核、存储、执行端和开发分类。建议从[总体架构](docs/architecture/overview.md)开始；模块职责见[模块与 KSP](docs/architecture/modules.md)，环境与命令见[构建](docs/development/building.md)。

## 许可证

本仓库以 [GPL-3.0](LICENSE) 发布。gVisor 与 systrap 副本保留 Apache-2.0 版权头，Corrosion 保留 MIT 许可证；第三方源码不手工格式化或改写。
