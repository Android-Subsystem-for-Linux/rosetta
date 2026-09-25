# 迁移与验收

## 源码和构建

- 根仓库从新的本地 Git 历史开始。box64 与 musl 在选定 release 节点建立本地 `rosetta` 分支；gVisor 按下一条的 `go` 分支起点处理。
- gVisor fork 的 `rosetta` 分支从上游 `go` 分支提交 `501da953ee3803d88004cba68c7cc85098c75dfb` 切出；该提交对应最新正式版 `release-20260921.0`。`mmap_min_addr`、`xattr` 和 `binfmt` 接缝各自独立提交。
- `core` 只导入 systrap 的 arm64 构建闭包。常规 Go 构建使用上述固定的 `go` 分支起点及生成件；baseline 测试二进制仍按其固定的上游源码和 Bazel 构建。
- Android 产物最终只有一个 `libgojni.so`。Gradle、Go、Rust 与 C 使用常规工具链构建。

## 功能验收

1. Android 工作进程中的 Stalker 拦截 arm64 `svc`，宿主不执行被拦截的系统调用，原始 PC 与寄存器状态正确。
2. 工作进程与 sentry 使用 gVisor systrap 共享内存协议交换系统调用请求和结果。
   Stalker 的 `svc` 回调没有宿主 SIGSYS，worker 将现场 PC 设为原始 `svc` 地址加 4，并使用原版 `CONTEXT_STATE_SYSCALL_TRAP` 状态。
3. 工作进程的内存映射符合 sentry 预期；映射 FD 经 `SCM_RIGHTS` 跨进程传递。
4. 客体线程生命周期、信号、clone/fork、exec 和缺页处理无需宿主 ptrace 或通过 clone 创建 stub 进程。
5. arm64 baseline 的 253 个既有目标中，通过数不少于 184，且没有非预期失败。

目前在模拟器 shell 进程中验证了 `svc` 拦截、原始 PC、Rust 原生栈转移、systrap 队列交接、宿主 syscall 请求页，以及空 memfd 底板的 SIGBUS 行为。解除映射时 Rust 用同一空 memfd 直接替换旧映射；设备验证了替换后获得读权限仍触发 SIGBUS。已缓存的 guest 代码块重新进入时，块入口回调可以一次性恢复分支占用的 `x17`；原生续跑入口还验证了 `x19`、NZCV、Q0、FPCR 和 FPSR 的恢复。一个进程级 Stalker 同时跟踪两个线程的探针通过：客体 TPIDR 值各自保存在 bionic TLS 中，真实 TPIDR 保持不变；控制线程按基本块起始地址失效缓存后，guest 执行了更新后的指令。当前原型对每个 guest 块都运行入口回调，尚未评估开销。Gum 的 syscall 回调本身不能写回 `x19`；完整客体现场仍需覆盖其余寄存器与信号路径。直接对已缓存块调用 Gum `recompile` 的原型曾触发 PC 未对齐异常，因此当前不依赖该调用。应用 Service 进程尚未接入，baseline 尚未完成。
