# 文档目录

本目录说明 Rosetta 怎么工作、现在能做到什么，以及代价和限制。产品执行端正从 a64shim 切换到 shim，状态见[总体架构](architecture/overview.md#执行端)。

阅读路径：[总体架构](architecture/overview.md) → [Worker 与角色](workers/roles.md) → [shim 概览](shim/overview.md) → [Box64](x64/box64.md) → [构建](development/building.md)。

## 架构

| 文档 | 内容 |
|---|---|
| [总体架构](architecture/overview.md) | 进程、角色、执行路径、执行端状态与已知限制 |
| [模块与 KSP](architecture/modules.md) | 模块职责、512 个普通 Service 组件 |
| [安全模型](architecture/security.md) | 普通应用 UID、执行线程 seccomp |

## Worker

| 文档 | 内容 |
|---|---|
| [角色与 Factory](workers/roles.md) | ServiceLoader、AutoService、Context/作用域 |
| [管理与身份](workers/management.md) | Supervisor、WorkerManager、协程树 |
| [生命周期](workers/lifecycle.md) | 出生、认养、死亡、设备重启 |
| [空闲 stub](workers/executor-pool.md) | 同 sentry 内的 executor 复用与最终退役 |

## 进程间接口

| 文档 | 内容 |
|---|---|
| [Mac runsc 接入](ipc/runsc-grpc.md) | [启动与重绑](ipc/runsc-control.md) · [参数/stdio/取消](ipc/runsc-stream.md) |
| [Binder](ipc/binder.md) | 共同进程接口、角色方法与类型 |
| [Kotlin ↔ Go](ipc/native-bindings.md) | 直接参数、批量 PB、FD、JSON 例外 |
| [Executor 引导](ipc/executor-bootstrap.md) | 单源 PB、资源与就绪结果 |
| [执行端信号](ipc/executor-signals.md) | pipe 绑定线程身份、中断与强制终止 |
| [ExecutorControl](ipc/executor-control.md) | D-Bus 双向控制与资源压力 |
| [映射文件](ipc/mapping-files.md) | FilesUpdated、权限升级、闲置与回收 |

## gVisor 与内核

| 文档 | 内容 |
|---|---|
| [gVisor 分支](gvisor/fork.md) | 上游基线、补丁主题、升级规则 |
| [systrap 副本](gvisor/systrap.md) | hosted 接缝、单核配置、差异审计与规则 |
| [hostcompat](gvisor/hostcompat.md) | Android/Linux 宿主兼容 |
| [内核装配](runtime/kernel-capabilities.md) | 根挂载、虚拟 cgroup/NIC、真实 PTY |
| [rootfs 输入](runtime/rootfs.md) | 调用方提供镜像，框架统一装载程序 |
| [内存文件](runtime/memory.md) | memfd、JIT arena 与引用生命周期 |
| [NT 同步设备](runtime/ntsync.md) | 树外 Go 设备、原子等待与 FD 生命周期 |
| [静态资源](runtime/assets.md) | assets/embed 与只读 guest 资源树 |

## 存储

| 文档 | 内容 |
|---|---|
| [数据库](storage/database.md) | 三个库的归属，含 cache.db |
| [宿主文件系统](storage/filesystem/architecture.md) | [appfs 宿主操作与元数据](storage/filesystem/backend.md) · [操作恢复](storage/filesystem/recovery.md) |
| [所有权与权限](storage/metadata/overview.md) | UID/GID、真实 mode、ACL、inode 生命周期 |
| [文件属性表](storage/metadata/storage.md) | file_ownership、file_xattrs、file_links |
| [共享属性一致性](storage/metadata/concurrency.md) | 跨容器、已有 FD、capability 清除 |
| [临时 DAC](storage/metadata/dac.md) | 必要权限增补、恢复与宿主上限 |
| [link2symlink](storage/hardlinks/architecture.md) | 固定 256 桶、布局与成本 · [锁规则](storage/hardlinks/locking.md) · [生命周期](storage/hardlinks/lifecycle.md) |

## 执行端 shim

| 文档 | 内容 |
|---|---|
| [shim 概览](shim/overview.md) | 现状、模块、x86_64 路径、能力边界、依赖 |
| [代码生成](shim/codegen.md) | 寄存器契约、地址平移、系统指令、区域与跨产物控制流 |
| [x64 前端](shim/x64.md) | 内存序、SSE、整数与标志、原子、SIMD、控制流，与 Box64 默认配置的异同 |
| [精确恢复](shim/recovery.md) | 恢复记录、提交边界、延迟标志与 REP 规则 |
| [运行时](shim/hosted.md) | 所有权、暂停与映射编辑、取码与持久缓存、跳转表、源码一致性 |
| [x64rt 与跨 ISA 调用](shim/x64rt.md) | 同一原生调用内的 ISA 切换、bridge 直接调用 |

## x64

| 文档 | 内容 |
|---|---|
| [Box64](x64/box64.md) | 成品与固定版本、装载适配、上游行为、失败归属 |

## 开发指南

| 文档 | 内容 |
|---|---|
| [构建](development/building.md) | 工具链、SDK 级别、命令、发布构建 |
| [参与开发](development/contributing.md) | 工作流程 |
| [质量检查](development/quality.md) | lint、格式化与例外规则 |
| [Protobuf 生成](development/protobuf.md) | 单源 schema 与三种语言的生成 |
| [测试](development/testing.md) | 设备规则、测试层次、工具索引 |
| [测量方法](development/performance.md) | 证据、分层、条件、取舍与报告 |

## 验收与结果

| 文档 | 内容 |
|---|---|
| [验收契约](development/validation.md) | ARM64 baseline、定点清单、宿主文件系统验收 |
| [上游测试接入](development/upstream-tests.md) | 超时口径、隔离与分片、额外前提 |
| [Box64 官方测试](development/x64-validation.md) | x64 验收集合与运行 |
| [ntsync 测试](development/ntsync-validation.md) | 官方 selftests 与契约测试 |
| [验收结果](results/acceptance.md) | baseline、定点验证、Box64 官方测试 |
| [shim 分层成本](results/shim.md) | DBT、系统调用、端到端与原生对照 |
| [Box64 原生成本](results/box64-native.md) | 原版 Box64 相对原生 ARM64 |
| [宿主文件系统原语成本](results/filesystem.md) | 名字、属性与数据路径的绝对成本 |

## 旧执行端 a64shim（切换后删除）

[a64shim 文档](a64shim/README.md)：执行模型、块翻译、控制流、源码一致性、共享缓存与历史测量。

## 工具说明

工具说明放在代码旁，索引见[测试](development/testing.md#工具说明)：[shim/tools](../shim/tools/README.md)、[tests/upstream](../tests/upstream/README.md)、[a64bench](../tests/bench/a64bench/README.md)、[box64bench](../tests/bench/box64bench/README.md)、[a64dispatch](../tests/bench/a64dispatch/README.md)、[jitbench](../tests/bench/jitbench/README.md)、[ntsync](../tests/ntsync/README.md)、[dbt_fgs_probe](../tests/dbt_fgs_probe/README.md)。协作规则只在 [AGENTS.md](../AGENTS.md) 维护。
