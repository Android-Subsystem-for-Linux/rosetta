# 迁移与验收

## 源码和构建

- 根仓库从新的本地 Git 历史开始。box64 与 musl 在选定 release 节点建立本地 `rosetta` 分支；gVisor 按下一条的 `go` 分支起点处理。
- gVisor fork 的 `rosetta` 分支从上游 `go` 分支提交 `501da953ee3803d88004cba68c7cc85098c75dfb` 切出；该提交对应最新正式版 `release-20260921.0`。`mmap_min_addr`、`xattr` 和 `binfmt` 接缝各自独立提交。
- `core` 只导入 systrap 的 arm64 构建闭包。常规 Go 构建使用上述固定的 `go` 分支起点及生成件；baseline 测试二进制仍按其固定的上游源码和 Bazel 构建。
- Android 产物最终只有一个 `libgojni.so`。Gradle、Go、Rust 与 C 使用常规工具链构建。
- Android 构建固定 AGP 9.4.1 与 Gradle 9.6.0；[AGP 官方 API 目录](https://developer.android.com/reference/tools/gradle-api)将 9.4.1 列为当前稳定版。
- 注册、发现、编排者更替和容器状态按[注册与发现](registration-discovery.md)接线；控制 RPC 与 systrap 映射 FD 按[文件描述符传递](fd-transfer.md)接线。
- Android worker 的出生与一次性会合按[worker 出生与会合](spawn.md)接线；槽位只在 Kotlin 中存在。
- 原版 systrap 与 Android 的剩余差异见[平台兼容边界](platform-compatibility.md)。
- Android 演示页和 gateway 使用 [OCI 容器接入](oci.md)约定的标准 `config.json`。

## 功能验收

1. Android 工作进程中的 Stalker 拦截 arm64 `svc`，宿主不执行被拦截的系统调用，原始 PC 与寄存器状态正确。
2. 工作进程与 sentry 使用 gVisor systrap 共享内存协议交换系统调用请求和结果。
   Stalker 的 `svc` 回调没有宿主 SIGSYS，worker 将现场 PC 设为原始 `svc` 地址加 4，并使用原版 `CONTEXT_STATE_SYSCALL_TRAP` 状态。
3. 工作进程的内存映射符合 sentry 预期；映射 FD 经 `SCM_RIGHTS` 跨进程传递。
4. 客体线程生命周期、信号、clone/fork、exec 和缺页处理不依赖长期存活的宿主子进程；客体指令始终在 AMS 管理的 worker Service PID 内执行。控制目标线程所需的短时 ptrace 辅助进程可以使用，并须在正式 Android 环境验证。
5. arm64 baseline 的 253 个既有目标中，通过数不少于 184，且没有非预期失败。

目前在模拟器 shell 进程中验证了 `svc` 拦截、原始 PC、systrap 队列交接、宿主 syscall 请求页，以及空 memfd 底板的 SIGBUS 行为。一个进程级 Stalker 同时跟踪两个线程的探针通过：客体 TPIDR 值各自保存在 bionic TLS 中，真实 TPIDR 保持不变；控制线程按基本块起始地址失效缓存后，guest 执行了更新后的指令。普通 syscall 的共享现场交接与直接续跑探针连续通过三次，缓存命中未重新变换块。完整信号帧恢复寄存器、PSTATE 和 FPSIMD 后进入 Gum 变换块，冷入口、缓存入口、跨上下文切换、共享 memfd 装配及有序映射 FD 通道的设备探针均通过；详见[Stalker 入口验证](stalker-entry.md)。正式构建已去掉每块恢复回调和退出跳板。临时 FGS APK 已在两个独立的 AMS 前台 Service PID 间完成 FD 会合及三次 `svc`：arm64 guest 在 executor PID 内执行，sentry PID 验证首次全帧入口、同上下文直返和跨上下文入口。Kotlin spawn 和容器 baseline 尚未完成。
