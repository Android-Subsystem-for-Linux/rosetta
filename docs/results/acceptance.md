# 验收结果

[文档目录](../README.md) · [验收契约](../development/validation.md) · [Box64 官方测试](../development/x64-validation.md) · [文件系统性能](filesystem.md)

**当前 debug APK 在 API36 ARM64 模拟器上，ARM64 baseline 为 252/256，Box64 官方测试为 34/34。** ARM64 与固定参考集合逐目标、分片和测试体零回退，四项已知失败保留原结果。保存恢复、跨容器文件所有权、decorfs 与 cache.db 的专项在上一份产物上通过；之后的改动只在 shim 执行端，这些专项没有重跑。

## 产物与验证范围

| 项目 | 标识或条件 |
|---|---|
| 源码 | 提交 `b482fe77d34b139a27b7a108267572502c9fc303`，工作树无改动 |
| 产品 APK | debug，SHA-256 `9f9a95d57b405af95aca3dddb23d4f47eee238f7ac372f21873d6fa25f2a339b` |
| 测试 APK | SHA-256 `15c2d00ff4a21d70976dc43bd27fd22182b1b142aab1b951ffc5e6d6e57a9c02` |
| runsc | SHA-256 `f6bf2a095882b141dcc763ff0d2b6f183b4bc23a5b65754a0ecc12cb8669ba75` |
| 产品测试环境 | API36 ARM64 模拟器，8 个 vCPU，4 KiB 页；ARM64 baseline 与 Box64 测试使用同一安装产物。4 个 vCPU 时 `affinity_test` 的 guest 亲和掩码只有 1 个 CPU，5 个测试体失败，参考轮与本轮都用 8 个 |
| 上一份产物 | 提交基点 `3c79312bfdc0a6653c152647baf320d8c7017a4a` 加工作树补丁（SHA-256 `7d355f81360ba591effd17f3c91765432ddba181c4b932443a873a71adf2735e`），APK SHA-256 `b5681a20efc108400ed5fce8f42292ba2f5ee1f8b757237049a097a1769e2575`；下表标为“上一产物”的专项属于它 |

模拟器结果用于判断正确性。真机性能及独立 Hosted 的构建条件见[文件系统成本](filesystem.md)，不把独立入口的性能当作 APK 启动成本。

```mermaid
flowchart LR
    F["冻结源码 / APK / 原始输入"] --> A["ARM64 完整目标与分片"]
    F --> X["Box64 原版 CTest 与参考输出"]
    F --> C["保存恢复 / 共享 inode"]
    A --> V["原判定 + 参考通过集合逐层比较"]
    X --> V
    C --> V
```

## 验证一览

| 验证项 | 结果 | 实际覆盖 |
|---|---|---|
| ARM64 baseline | 252/256 | 原版 256 个目标，Jobs2，原分片与时限 |
| Box64 官方测试 | 34/34 | 原测试件、参数、环境与逐字节输出比较，串行独立容器 |
| A64 checkpoint/restore | 4/4（上一产物） | 接续执行、leave-running、镜像提交失败、损坏镜像及失败回收 |
| 跨容器文件所有权 | 1/1（上一产物） | 两个容器及后续新容器共享同一 inode 的 owner，容器删除不清属性 |
| decorfs Go 包 | 通过（上一产物） | 共享属性、固定桶、命名与恢复、FD 生命周期、发布中断与交错提交 |
| decorfs VFS 定点 | 12/12（上一产物） | App UID 与 App 数据目录下运行；包含宿主 UDS/FIFO、目录快照、追加 flags、改名及 unlink 后 mmap |
| cache.db 存储 | 7/7（上一产物） | 独立 Android 测试二进制；替换增大/缩小、配额淘汰、回滚和 SIGKILL 事务边界 |
| 质量与构建 | 通过 | `./gradlew qualityCheck :app:assembleDebug :app:assembleDebugAndroidTest --warning-mode fail` |

Go 定点测试采用同源 embed 资源；真实产品测试走 APK assets 与既定启动、执行路径。普通 shell 下的 boot 宿主 UDS/FIFO 两项因权限不足失败；上述 App UID 定点及完整 baseline 的真实 App 夹具分别覆盖这些路径，不把 shell 的权限环境当作产品能力。

## ARM64 baseline

采用 gVisor `release-20261005.0` 的原 ELF 和[上游执行策略](../development/upstream-tests.md)。显式 timeout 优先，否则按 size 使用 Bazel 默认时限；每个上游分片分别计时，没有整目标统一 600 秒或每个子项重置预算。

| 层次 | 结果 |
|---|---|
| 目标 | 252/256：上游声明目标 247/251，补充诊断 5/5 |
| 分片 | 458/462；没有覆盖或时限策略核验错误 |
| 历史目标集合 | 231、240、250、252 项通过集合均无缺失、无回退 |
| 完整参考比较 | 参考与当前均通过 252 个目标、458 个分片、13,765 个测试体，三层零回退 |
| 较长测试 | `sigstop_test` 为 115.37 s，在上游 300 s 预算内 |

比较器同时核对原 ELF、rootfs 输入、分片成员与原始预算。单独的预检查或重跑结果不计入这份完整结果。

| 已知失败目标 | 当前失败 |
|---|---|
| `host_pty_test` | `HostPtyTest.Termios2` 的宿主 ioctl 返回 EACCES；另两项通过 |
| `iouring_test` | 26 项，`io_uring_setup` 返回 ENOSYS |
| `mmap_test` | `MMapTest.MapFixed64` 请求地址超出执行窗口；其余分片通过 |
| `socket_netlink_netfilter_test` | 251 项，NETLINK_NETFILTER 返回 EPROTONOSUPPORT |

## Box64 官方测试

Box64 提交 `e2345d735af36f7915ab861a55b489d69f2350c7` 的原版 CTest 清单 34 项全部通过，所有 guest 均 exit 0，stdout 与原参考逐字节一致。保留 FASTNAN、FASTROUND、AVX 等原环境，未缩减输入或更换判定器。

实际路径为 Mac runsc → Provider → Supervisor → Worker，普通 x64 ELF 经 rootfs、xta64 与 shim 执行；xta64 资源来自 APK assets。覆盖动态装载、C++ 线程、fork、contexts、longjmp、信号、x87、SSE/SSE4.2、AVX、AES、SHA、XSAVE 和 MMX。测试结束后容器清理检查通过。

## 文件系统与恢复的可观察行为

| 场景 | 验证结果 |
|---|---|
| 保存后恢复 | 原容器按约定退出，恢复输出准确接续保存点，无缺失或重复 |
| leave-running | 暂停容器保存后仍暂停，恢复运行正常结束；同一镜像可恢复两次 |
| 镜像提交失败 | 已存在目标保持不变，原 guest 继续运行 |
| 损坏镜像 | 恢复返回错误，新 Sentry 和 Worker 回收，后续有效镜像仍可恢复 |
| 共享属性 | 后续容器看到原 inode 的 guest owner，真实宿主 inode 与宿主 UID/GID 不变 |
| 提交发布 | 旧写者延迟发布不掩盖后续事务；提交与发布之间中断不会把恢复记录隐藏为“空” |
| 数据与目录句柄 | 失败写入不扩大缓存大小，重复清理不关闭复用 FD，独立目录描述保持各自快照和偏移 |

追加写按 Gofer Shared 的单 inode 协调范围验证，不把跨 Sentry 或宿主外部写者的原子追加列为通过项。其他使用边界见[宿主文件系统](../storage/filesystem/architecture.md)。

## 覆盖边界

| 范围 | 限制 |
|---|---|
| 平台与构建 | 产品完整结果覆盖 API36 模拟器的 debug APK，不能替代 API26/API29 或 release APK 的完整验收 |
| 独立执行专项 | x64 checkpoint、bridge 发射和完整 shim 真机库测试不在这份产物的验证集合中 |
| 其他平台故障语义 | SP 对齐故障的地址随宿主内核实现而异，独立测试核对同一次内核递送的原始地址与 guest 地址的换算。A64 非对齐跨页写在故障前可能部分提交，原生与翻译执行分别核对可写前缀 |
| 普通软件全集 | 未穷尽验收集合之外的软件和 Linux 生命周期组合 |
| x64 gVisor | 保留[主动诊断入口](../development/upstream-tests.md#x86_64-诊断)，不纳入 x64 默认验收 |
