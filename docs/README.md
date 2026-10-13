# 文档

第一次接触这个项目,按顺序读:

1. [总体架构](architecture/overview.md):目标、设计原则、进程与角色、仓库结构
2. [DBT 执行模型](dbt/execution.md):guest 指令怎样在 Android 进程里执行
3. [systrap 副本](gvisor/systrap.md) 与 [gVisor 分支](gvisor/fork.md):和上游的关系
4. [构建](development/building.md) 与 [参与开发](development/contributing.md)

## 架构

| 文档 | 内容 |
|---|---|
| [总体架构](architecture/overview.md) | 设计原则、进程与角色、跨语言边界、已知限制 |
| [模块与 KSP](architecture/modules.md) | Gradle 模块、包名、KSP 生成的 Worker 组件 |
| [安全模型](architecture/security.md) | 普通应用 UID、执行线程 seccomp |

## Worker

| 文档 | 内容 |
|---|---|
| [角色与 Factory](workers/roles.md) | Role、RoleFactory 与 AutoService 注册 |
| [管理与身份](workers/management.md) | Supervisor、WorkerManager、出生快照 |
| [生命周期](workers/lifecycle.md) | 启动、认养、回收与死亡 |
| [空闲 stub](workers/executor-pool.md) | executor 在同一 sentry 内的复用 |

## DBT(a64shim)

| 文档 | 内容 |
|---|---|
| [执行模型](dbt/execution.md) | 地址、TPIDR 与 syscall 三项虚拟化;执行线程与 context;代码缓存 |
| [块翻译](dbt/translation.md) | 块范围、访存钉住、引擎寄存器、出口、调用/返回配对、分支缓存 |
| [源码一致性](dbt/consistency.md) | 写保护、失效、发布与 executor 复用 |
| [性能](dbt/performance.md) | 固定产物的历史真机对照、剩余差距、慢测试归因、测量方法 |
| [QEMU TCG 参考](dbt/qemu-tcg.md) | 固定源码、当前发射成本、冷翻译与控制流优化候选 |
| [控制流优化目标](dbt/control-flow.md) | 有界热区域、短函数内联、单目标跳转接续与验收边界 |
| [Rust 引擎分配器](dbt/allocator.md) | mimalloc 的独立对照、影响边界与最小接入范围 |

## gVisor

| 文档 | 内容 |
|---|---|
| [gVisor 分支](gvisor/fork.md) | 基线、补丁系列、升级流程 |
| [systrap 副本](gvisor/systrap.md) | hosted 接缝、审计与同步 |
| [hostcompat](gvisor/hostcompat.md) | Android/Linux 宿主 syscall 兼容与 FileBackend 边界 |

## 进程间接口

| 文档 | 内容 |
|---|---|
| [runsc gRPC](ipc/runsc-grpc.md) | CLI 与 Supervisor 之间的双向流 |
| [Kotlin ↔ Go 参数](ipc/native-bindings.md) | 直接类型、批量 Protobuf 与 FD |
| [Executor 引导](ipc/executor-bootstrap.md) | 引导配置与就绪结果 |
| [Binder 接口](ipc/binder.md) | AIDL 方法与类型 |
| [ExecutorControl](ipc/executor-control.md) | Tgkill、FilesUpdated |
| [映射文件](ipc/mapping-files.md) | 映射 FD 的交付、复用与回收 |

## 运行时与存储

| 文档 | 内容 |
|---|---|
| [内核装配](runtime/kernel-capabilities.md) | root mount、虚拟 cgroup/NIC、PTY |
| [内存文件](runtime/memory.md) | 直接 memfd |
| [数据库](storage/database.md) | rosetta.db 的表所有权与 Worker 出生记录 |
| [DBT 共享缓存](storage/cache/architecture.md) | [目录与包格式](storage/cache/storage.md) · [并发与回收](storage/cache/concurrency.md) · [实施范围](storage/cache/implementation.md) |
| [宿主文件系统 · 目标方案](storage/filesystem/architecture.md) | [文件后端/directfs](storage/filesystem/backend.md) · [统一实施与清理](storage/filesystem/implementation.md) |
| [文件所有权与权限](storage/metadata/overview.md) | [表结构](storage/metadata/storage.md) · [共享属性](storage/metadata/concurrency.md) · [临时 DAC](storage/metadata/dac.md) · [inode 生命周期](storage/metadata/lifecycle.md) |
| [宿主硬链接兼容 · 目标方案](storage/hardlinks/architecture.md) | App 共享固定 256 桶、目录 flock、直接软链接与 DB 单表计数 · [并发协调](storage/hardlinks/locking.md) · [生命周期](storage/hardlinks/lifecycle.md) · [成本与验证](storage/hardlinks/performance.md) |
| [静态资源](resources/assets.md) | APK assets / embed 与只读 guest 挂载 |

## 开发

| 文档 | 内容 |
|---|---|
| [构建](development/building.md) | 环境、命令、构建链、发布构建 |
| [参与开发](development/contributing.md) | 工作流程、提交规范、代码约定、测试层次 |
| [质量检查](development/quality.md) | golangci-lint、rustfmt/Clippy、ktlint/detekt/Android Lint |
| [Protobuf 生成](development/protobuf.md) | schema、工具版本与三种语言的输出 |
| [上游测试接入](development/upstream-tests.md) | gVisor syscall 测试的隔离、分片与夹具 |
| [验收](development/validation.md) | baseline 标准、定点验证清单、性能报告要求 |

工具的使用说明放在代码旁:[上游测试](../tests/upstream/README.md)、[a64bench](../tests/bench/a64bench/README.md)、[FGS 探针](../tests/dbt_fgs_probe/README.md)。给自动化代理的协作规则见 [AGENTS.md](../AGENTS.md)。
