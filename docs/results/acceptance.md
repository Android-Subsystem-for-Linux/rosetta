# 验收结果

[文档目录](../README.md) · [验收契约](../development/validation.md) · [Box64 官方测试](../development/x64-validation.md) · [术语表](../guide/glossary.md)

当前 checkpoint/restore 产物的 ARM64 baseline 为 **252/256**，Box64 官方测试 **34/34**；A64 保存恢复、失败回收以及 x64 经 APK 的重复恢复均通过。ARM64 保留四项已知限制，API29 真机的 shim 库测试另有两项在未修改基线中也能复现的失败。

源码为 `441be31314e73e7821a946da5833089ad677c029` 加 checkpoint/restore 改动。下文产品测试绑定同一 debug APK，SHA-256 为 `5019a56c4bc97cad869c9a3cd5d2c6003b5acdc5540ee80d83bbb7ee5c22075f`；测试 APK 为 `096bd105f70b3b8fb2899b0b83b3d5a51173ff79b2b6b77e820ce1f757300084`。独立 Rust/Go 设备测试另按二进制指纹记录。

```mermaid
flowchart LR
    A["冻结源码、APK 与输入"] --> B["ARM64 baseline"]
    A --> X["Box64 官方测试"]
    A --> T["保存恢复与框架测试"]
    B --> R["保留失败、回退与未覆盖项"]
    X --> R
    T --> R
```

baseline 是固定输入下的完整回归；target 是测试目标，shard 是上游声明的分片，GTest body 是具体测试子项。历史通过集合用于查回退，不把历史单跑成绩计入当前通过数。

## 一览

| 验收项 | 结果 | 条件 |
|---|---|---|
| ARM64 baseline | 252/256；历史目标通过集合零回退 | API36 ARM64 模拟器，8 CPU、4 KiB 页，Jobs2 |
| Box64 官方测试（产品） | 34/34 | YAL-AL10 真机 ERLDU19614006718，API29 |
| checkpoint/restore（A64 产品） | 4/4 | 同一真机；含保存失败与部分恢复失败 |
| checkpoint/restore（x64 产品） | 同一镜像恢复三次，均 exit 0，输出无缺无重 | 同一真机；普通 x64/glibc ELF 经 rootfs、xta64 与 shim |
| shim 库测试（模拟器） | 821 通过、0 失败、39 忽略 | API36，CPU7 |
| shim 库测试（真机） | 819 通过、2 失败、39 忽略 | API29，CPU 掩码 `ff`；两项失败见下文 |
| bridge 执行与发射检查 | 9/9，发射字节可由 LLVM 解码 | API29 真机 |
| Android 框架测试 | 28 通过、1 条件跳过 | API29 真机，包含 checkpoint 4 项和 ExecutorPressure 7 项 |
| 质量检查与构建 | 通过 | `./gradlew qualityCheck :app:assembleDebug :app:assembleDebugAndroidTest --warning-mode fail` |

## ARM64 baseline

条件：API36 ARM64 模拟器（8 CPU、4 KiB 页）、上述 debug APK（dexopt speed）、上述源码、gVisor `release-20261005.0` 的原版 256 个目标、Jobs2。显式 timeout 优先，否则按上游 size 解析 Bazel 默认时限；每个上游分片独立计时，隔离策略和子项集合按[上游测试接入](../development/upstream-tests.md)冻结并核验。

| 项目 | 结果 |
|---|---|
| 目标 | 256 个中 252 通过：有上游声明的 251 个通过 247 个，无声明的 5 个补充诊断全部通过 |
| 分片 | 462 个中 458 通过；无覆盖或时限策略校验错误 |
| 历史目标比较 | 仓库保存的 231、240、250、252 项通过集合均无缺项、无回退 |
| 比较限制 | 缺少上一轮的 `summary.json` / `freeze.json`，不能确认跨轮 shard / GTest body 逐项零回退 |
| sigstop_test | 108.57 s，通过上游 300 s 预算 |

四个失败目标均对应[已知限制](../architecture/overview.md#已知限制)，未合并单跑结果，也未修改测试输入或判定：

| 目标 | 当前失败 |
|---|---|
| host_pty_test | `Termios2` 的宿主 ioctl 返回 EACCES；另两项通过 |
| iouring_test | 26 项，`io_uring_setup` 返回 ENOSYS |
| mmap_test | `MapFixed64` 请求 `0x300000000000`，超出执行地址窗口；其余分片通过 |
| socket_netlink_netfilter_test | 251 项，NETLINK_NETFILTER 返回 EPROTONOSUPPORT |

## Box64 官方测试

Box64 提交 `e2345d735af36f7915ab861a55b489d69f2350c7` 的原版 CTest 清单 34 项全部 exit 0，stdout 与原参考逐字节一致。保留原测试件、参数、环境变量（FASTNAN、FASTROUND、AVX 等）和判定规则，每项独立容器串行执行。路径为 Mac runsc → Provider → Supervisor → Worker，xta64 资源由 APK assets 装入。

覆盖动态装载、A64 glibc wrapping、C++ 线程、fork、contexts、longjmp 与信号、x87、SSE/SSE4.2、AVX、AES、SHA、XSAVE 与 MMX。测试 rootfs 不含 x64 动态链接器或 x64 glibc；`x64lib` 是 Box64 上游自带的未 wrap 模拟库。API29 的 tar 无权保留归档中的宿主 UID/GID；制备阶段保留此错误记录，并核对全部落地输入的 SHA-256，测试本身与比较器不变。

## checkpoint 与框架测试

保存内容、接口和限制见 [checkpoint 与 restore](../runtime/checkpoint.md)。

| 测试 | 可观察结果 |
|---|---|
| A64 保存与恢复 | 默认 checkpoint 使原容器以 0 退出；恢复后的输出恰好接续保存点 |
| leave-running | 暂停中的容器保存后保持暂停，恢复运行后正常结束；同一镜像可恢复两次，输出均正确 |
| 镜像提交失败 | `checkpoint.img` 被目录占用导致提交失败；原容器继续运行，已有目标保持不变 |
| 损坏镜像 | 截断镜像使恢复报错；新 Sentry 终止、目标容器 stopped、Worker 回收；另建容器仍可恢复有效镜像 |
| x64 产品恢复 | 普通 x64/glibc 程序输出 60 次计数及平方和；保存前 9 行，每次恢复后 51 行，三次拼接均与独立预期一致，退出码均为 0 |
| bridge 缺页 | 三段公开状态分别跨页，在不可访问或只读时保留 A64 返回现场；映射恢复后正确返回 x64 |
| ExecutorPressure | 7/7，覆盖失败 init/exec、共享 inode、idle 复用、组件压力与持久缓存生命周期 |

Android 框架测试还覆盖角色注册、进程数据库、文件通道取消和协程生命周期。`RunscEdgeBindingTest.sharedBindingReconnectionAndRejectedAttempts` 因未提供宿主 `TestAndroidBindingCallbacks` 驱动而跳过，不能计为通过。

Go 设备测试按权限要求核对：API36 普通 shell 下 appfs 全包及其他 10 个包通过，boot 中的宿主 UDS/FIFO 两项因权限不足失败；API32 root 环境下 boot 全包通过。root 绕过 DAC 权限检查，使 appfs 的三项权限恢复测试不能到达预期路径，因此 appfs 以普通 shell 的结果为准。这些结果不等同于某一权限环境下全套无失败。

## shim 真机失败

API29 真机完整库测试保留以下两项失败。未修改的 `441be31` 二进制也能复现，未修改断言或把重跑成绩合并进完整库测试结果。

| 测试 | 现象与核对 |
|---|---|
| 跨页访存差分 | 地址 `0xffc` 的 STR 在故障前可见的四字节前缀不同：翻译执行为 `0x90101010`，原生为 `0x87878787`。未修改基线在 `ff` 掩码下 10 次有 1 次复现，固定 CPU0 或 CPU7 各 10 次未复现；具体原因尚未确定 |
| SP 对齐 | `si_code` 实际为 9，断言期望 BUS_ADRALN（1）；未修改基线同样失败 |

## 当前 debug 产品成本

条件：YAL-AL10 / ERLDU19614006718、API29、上述源码与 debug APK，CPU 掩码 `ff`、nice 1；相同 C 输入分别运行原生 A64、原版 Box64、产品 A64 和产品 x64。每项三次进程执行，计算、syscall 和分配负载每次六轮；分层测试核对实际执行 TID，整程序墙钟轮不插入线程检查等待。48 次分层执行与 12 次整程序执行均退出 0，输出校验通过。

| 项目（中位数） | 原生 A64 | 原版 Box64 | 产品 A64 | 产品 x64 |
|---|---:|---:|---:|---:|
| 分配、建树、释放程序，含启动与六轮运行 | 0.1274 s | 0.1652 s | 1.8530 s | 2.3263 s |
| getpid 往返 | 0.326 µs | 0.366 µs | 2.437 µs | 3.114 µs |
| futex EAGAIN | 0.445 µs | 0.495 µs | 2.951 µs | 3.625 µs |
| 8 字节 pipe 往返 | 1.095 µs | 1.198 µs | 6.853 µs | 8.901 µs |

墙钟包含宿主命令到退出的完整路径，产品路径包含接入和 Worker 启动。A64 输入链接 musl，x64 输入使用 glibc wrapping，分配器差异不能全部归因于 DBT。这里没有修改前后同产物条件的 A/B，也没有完整 CPU/PSS 成本分解，不能据此宣称优化收益。独立 release Hosted 与普通 LuaJIT 程序的测量条件另见[分层成本](shim.md)。

## 覆盖缺口

| 缺口 | 说明 |
|---|---|
| 跨轮分片与子项比较 | 上一轮冻结报告不在本机；只有仓库中的目标通过集合可比较 |
| 普通软件全集 | 验收集合之外的完整程序与 Linux 生命周期未穷尽 |
| x64 信号现场 | 尚无通过的 YMM 信号现场专项探针 |
| clone3 | Box64 对 x64 `clone3`（435）返回 ENOSYS |
| 持久缓存 | 多块 bundle 与普通绝对内存地址的重定位未实现 |
| API26 / release APK | 当前结果覆盖 API29 真机和 API36 模拟器的 debug APK，不能替代 API26 或 release APK 的完整验收 |
| x64 gVisor | 保留[主动诊断入口](../development/upstream-tests.md#x86_64-诊断)，当前产物未重跑；不纳入 x64 默认验收 |
