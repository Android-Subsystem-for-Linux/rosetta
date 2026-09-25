# 迁移与验收

## 源码和构建

- 根仓库从新的本地 Git 历史开始。需要 fork 的第三方仓库在选定 release 节点建立本地 `rosetta` 分支。
- gVisor fork 的 `mmap_min_addr`、`binfmt`、`xattr` 改动分别提交。
- `core` 只导入 systrap 的 arm64 构建闭包。Go 构建优先研究与选定 release 对应的上游合成 `go` 分支；上游说明该分支包含生成件，但不保证直接构建 `runsc`。baseline 测试所需的上游构建另行处理。
- Android 产物最终只有一个 `libgojni.so`。Gradle、Go、Rust 与 C 使用常规工具链构建。

## 功能验收

1. Android 工作进程中的 Stalker 拦截 arm64 `svc`，宿主不执行被拦截的系统调用，原始 PC 与寄存器状态正确。
2. 工作进程与 sentry 使用 gVisor systrap 共享内存协议交换系统调用请求和结果。
3. 工作进程的内存映射符合 sentry 预期；映射 FD 经 `SCM_RIGHTS` 跨进程传递。
4. 客体线程生命周期、信号、clone/fork、exec 和缺页处理无需宿主 ptrace 或通过 clone 创建 stub 进程。
5. arm64 baseline 的 253 个既有目标中，通过数不少于 184，且没有非预期失败。

目前的 Stalker 探针只在模拟器 shell 进程中验证了单次 `svc` 拦截、结果替换与原始 PC。第 1 项仍需在应用 Service 进程中验证，其余项目尚未完成。
