# 文档目录

文档说明项目怎么工作、现在能做到什么，以及还有哪些代价和限制。架构和接口只维护现行契约；性能与验收分别维护，测量指纹集中放在[复现附录](development/measurements.json)。

## 从问题开始

| 你想了解 | 从这里读起 |
|---|---|
| 整个系统如何运行 Linux 程序？ | [总体架构](architecture/overview.md) |
| 为什么需要多个进程，各自做什么？ | [Worker 与角色](workers/roles.md) |
| ARM64 现在多快，优化的收益和代价是什么？ | [DBT 性能](dbt/performance.md) |
| 怎样区分翻译开销与系统调用开销？ | [分层性能研究](development/performance.md) |
| x64 跑多快，哪些能力仍有限制？ | [x64 性能](dbt/x64-performance.md) · [Box64 能力边界](dbt/box64-assets.md#透明性的范围) |
| 哪些测试通过，哪些还不能通过？ | [验收结果](development/validation.md) |
| a64shim有哪些已知缺陷和优化空间？ | [正确性与性能限制](dbt/limitations.md) |
| TCP 端口复用的波动如何分层定位？ | [TCP 复用诊断方案](development/tcp-reuse.md) |
| 宿主文件为何能表现为 Linux 文件？ | [文件系统](storage/filesystem/architecture.md) · [所有权与权限](storage/metadata/overview.md) |
| 如何构建、验证或修改项目？ | [构建](development/building.md) · [质量检查](development/quality.md) · [协作规则](../AGENTS.md) |

## 架构与 Worker

| 文档 | 内容 |
|---|---|
| [总体架构](architecture/overview.md) | 进程、角色、执行路径与边界 |
| [模块与 KSP](architecture/modules.md) | 模块职责、512 个普通 Service 组件 |
| [安全模型](architecture/security.md) | 普通应用 UID、执行线程 seccomp |
| [角色与 Factory](workers/roles.md) | ServiceLoader、AutoService、Context/作用域 |
| [管理与身份](workers/management.md) | Supervisor、WorkerManager、协程树 |
| [生命周期](workers/lifecycle.md) | 出生、认养、死亡、设备重启 |
| [空闲 stub](workers/executor-pool.md) | 同 sentry 内使用后的 executor 复用 |

## 新一代执行端（shim，开发中）

| 文档 | 内容 |
|---|---|
| [shim 执行端](architecture/shim.md) | 双前端与共享后端、寄存器契约、区域与原生分派、源码一致性、能力边界 |
| [Hosted 执行](architecture/shim-hosted.md) | 引导、生命周期、暂停与映射编辑、取码复用、分派同步 |
| [分层成本](development/performance.md#新-shim-的分层成本) | DBT、syscall 与整程序的当前原生对照 |

## DBT（a64shim，现行产品）

| 文档 | 内容 |
|---|---|
| [执行模型](dbt/execution.md) | 地址、TLS、syscall 与完整现场 |
| [块翻译](dbt/translation.md) | 寻址、寄存器、出口、指令覆盖 |
| [控制流区域](dbt/control-flow.md) | 有界内联、稳定目标、热函数入口 |
| [采样生命周期](dbt/sampling.md) | 稳定索引、64 次统计、页与预算 |
| [返回续点](dbt/returns.md) | 私有返回栈、匹配与通用回退 |
| [控制流研究](dbt/dispatch/design.md) | [布局与汇编](dbt/dispatch/layout.md) · [候选模型](dbt/dispatch/measurements.md)；测量遵守[分层规范](development/performance.md) |
| [源码一致性](dbt/consistency.md) | 保护、失效、版本替换与发布 |
| [Box64 / x64 适配](dbt/box64.md) | 双层翻译、JIT 页恢复与运行边界 |
| [Box64 成品资源](dbt/box64-assets.md) | 固定预编译包、ELF 装载、assets 供给与上游限制 |
| [性能](dbt/performance.md) | 当前产物的真机收益、回退和空间成本 |
| [x64 性能对照](dbt/x64-performance.md) | 同算法真机对照、异常复现与测量限制 |
| [Box64 官方测试性能](dbt/box64-tests-performance.md) | 34项整程序原生对照、重点重复运行与CPU诊断 |
| [正确性与性能限制](dbt/limitations.md) | 合法指令、故障现场、轮询、缓存及生命周期边界 |
| [Rust 分配器](dbt/allocator.md) | mimalloc 的范围与独立对照 |
| [QEMU 与参考实现](dbt/qemu-tcg.md) | 固定源码与本项目的取舍 |

## gVisor 与运行时

| 文档 | 内容 |
|---|---|
| [gVisor 分支](gvisor/fork.md) | 上游基线、七个主题、升级规则 |
| [systrap 副本](gvisor/systrap.md) | hosted 接缝与差异审计 |
| [hostcompat](gvisor/hostcompat.md) | Android/Linux 宿主兼容 |
| [内核装配](runtime/kernel-capabilities.md) | 根挂载、虚拟 cgroup/NIC、真实 PTY |
| [rootfs 输入](runtime/rootfs.md) | 调用方提供镜像，框架统一装载程序 |
| [NT 同步设备](runtime/ntsync.md) | 树外 Go 设备、原子等待与 FD 生命周期 |
| [内存文件](runtime/memory.md) | memfd、JIT 与引用生命周期 |
| [静态资源](resources/assets.md) | assets/embed 与只读 guest 资源树 |

## 进程间接口

| 文档 | 内容 |
|---|---|
| [Mac runsc 接入](ipc/runsc-grpc.md) | [Provider 启动/引导](ipc/runsc-control.md) · [参数/stdio/取消](ipc/runsc-stream.md) |
| [Binder](ipc/binder.md) | 共同进程接口、角色方法与类型 |
| [Kotlin ↔ Go](ipc/native-bindings.md) | 直接参数、批量 PB、FD、JSON 例外 |
| [Executor 引导](ipc/executor-bootstrap.md) | 单源 PB、资源与就绪结果 |
| [执行端信号](ipc/executor-signals.md) | pipe 绑定线程身份、中断与强制终止 |
| [ExecutorControl](ipc/executor-control.md) | FilesUpdated |
| [映射 FD](ipc/mapping-files.md) | 关联同步、权限升级、闲置与回收 |
| [映射 FD 真机诊断](development/mapping-fd-performance.md) | 首次交付、闲置复用率与锁等待 |

## 存储与文件系统

| 文档 | 内容 |
|---|---|
| [数据库](storage/database.md) | Supervisor 管理记录与 Go 文件系统属性各自归属 |
| [DBT 共享缓存](storage/cache/architecture.md) | [存储与包](storage/cache/storage.md) · [并发与回收](storage/cache/concurrency.md) |
| [宿主文件系统](storage/filesystem/architecture.md) | [FileBackend 与 directfs/LISAFS](storage/filesystem/backend.md) |
| [跨存储操作恢复](storage/filesystem/recovery.md) | [文件后端性能与成本](storage/filesystem/performance.md) |
| [所有权与权限](storage/metadata/overview.md) | UID/GID、真实 mode、ACL、inode 生命周期 |
| [文件属性表](storage/metadata/storage.md) | file_ownership、file_xattrs、file_links |
| [共享属性一致性](storage/metadata/concurrency.md) | 跨容器、已有 FD、capability 清除 |
| [临时 DAC](storage/metadata/dac.md) | 必要权限增补、恢复与宿主上限 |
| [l2s 硬链接兼容](storage/hardlinks/architecture.md) | 全局 256 桶、布局与成本 |
| [l2s 锁规则](storage/hardlinks/locking.md) | 目录 flock、共享读者、排序复核 |
| [l2s 生命周期](storage/hardlinks/lifecycle.md) | 转换、名字、计数与异常边界 |

## 开发与验收

[构建](development/building.md) · [参与开发](development/contributing.md) · [质量检查](development/quality.md) · [Protobuf 生成](development/protobuf.md) · [上游测试接入](development/upstream-tests.md) · [验收](development/validation.md) · [隔离测试执行边界](development/isolated-tests.md) · [ntsync 测试](development/ntsync-validation.md) · [Box64 测试](development/x64-validation.md) · [gVisor x64 诊断矩阵](development/x64-failures.md)

工具说明放在代码旁：[上游测试](../tests/upstream/README.md)、[a64bench](../tests/bench/a64bench/README.md)、[FGS 探针](../tests/dbt_fgs_probe/README.md)。协作规则只在 [AGENTS.md](../AGENTS.md) 维护。
