# Rosetta

在普通 Android 应用里运行 arm64 Linux 容器。不需要 root,不需要虚拟化,也不修改系统。

- **Linux 内核语义**来自 [gVisor](https://gvisor.dev) 的 Sentry,以 Go 编译进应用。
- **guest 指令**由纯 Rust 的动态二进制翻译器 a64shim 执行。宿主与 guest 都是 arm64,绝大多数指令原样发射,只虚拟化地址、TPIDR_EL0 和 syscall。
- **进程**全部是 Android AMS 管理的普通 Service:Supervisor 是唯一的前台服务,sentry、gofer、executor 各自运行在独立的 Worker 进程里。
- **与上游的关系**:Sentry 使用上游 systrap 协议;a64shim 在 executor 进程里复刻上游 stub 的执行环境,差异部分走 D-Bus。gVisor 分支只保留 7 个按主题拆分的补丁。

```mermaid
flowchart LR
    CLI["runsc CLI"] <-->|gRPC| Sup["Supervisor<br/>Kotlin"]
    Sup --> S["sentry<br/>Go / gVisor"]
    S <-->|LISAFS| G["gofer<br/>Go"]
    S <-->|"systrap + D-Bus"| E["executor ×N<br/>Rust DBT"]
```

## 现状

- 上游 gVisor syscall 测试(release-20261005.0,256 个目标)在 API 36 模拟器上通过 250–251 个;剩余失败来自宿主权限或环境限制。
- 真机上计算与规整访存的热代码与原生持平;调用/返回与间接跳转约 2.7–3×;一次 getpid 往返约 2.8 µs。数字与差距见 [DBT 性能](docs/dbt/performance.md)。
- 只支持 arm64 guest、4 KiB 页设备,minSdk 26。

## 快速开始

```sh
git clone --recursive <仓库地址> && cd rosetta
./gradlew :app:assembleDebug
adb install app/build/outputs/apk/debug/app-debug.apk
adb shell cmd package compile -m speed -f com.github.rosetta.app

(cd core && GOOS=android GOARCH=arm64 CGO_ENABLED=0 go build -o ../tests/build/runsc ./cmd/runsc)
adb push tests/build/runsc /data/local/tmp/
adb shell /data/local/tmp/runsc -network none run --bundle <OCI bundle 目录> <容器名>
```

OCI bundle 的 rootfs 要放在应用私有目录里(`/data/user/0/com.github.rosetta.app/files/...`),`tests/bench/a64bench/run_device.py` 是一个完整的布置与运行示例。环境要求与构建链见 [构建](docs/development/building.md)。

## 文档

- [文档目录](docs/README.md)
- [总体架构](docs/architecture/overview.md)
- [DBT 执行模型](docs/dbt/execution.md)
- [gVisor 分支](docs/gvisor/fork.md) · [systrap 副本](docs/gvisor/systrap.md)
- [参与开发](docs/development/contributing.md) · [验收](docs/development/validation.md)

## 仓库结构

| 目录 | 内容 |
|---|---|
| `app/` | Compose 控制台与测试夹具 |
| `workers/` | Supervisor、WorkerService 与角色的 Kotlin 部分 |
| `core/` | Go:gVisor 接入、sentry/gofer、systrap 副本、runsc CLI |
| `a64shim/` | Rust:DBT 与 systrap stub 复刻 |
| `proto/` | Protobuf schema |
| `annotations/`、`ksp/` | Worker 组件生成 |
| `third_party/` | gVisor 分支、Corrosion |
| `tests/` | 上游 syscall 测试接入、a64bench |

## 许可证

本仓库以 [GPL-3.0](LICENSE) 发布。

- `third_party/gvisor` 与 `third_party/corrosion` 保留各自的许可证(gVisor 为 Apache-2.0,Corrosion 为 MIT)。
- `core/pkg/sentry/platform/systrap` 是 gVisor systrap 的副本,文件保留原 Apache-2.0 版权头。Apache-2.0 代码可以并入 GPL-3.0 作品,反之不行。
