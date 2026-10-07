# 交付要求

[总览](target-architecture.md) · [AIDL](aidl-architecture.md) · [验收](acceptance.md)

**目标接口与所有权必须唯一，不保留旧接口适配或两套生命周期。**

```mermaid
flowchart TB
    Roles["固定启动身份与角色"] --> Capability["按职责授予 Binder / FD"]
    Capability --> Once["独立工具一次性探测"]
    Once --> Runtime["固定内存后端，初始化运行资源"]
    Runtime --> Recovery["现有实例引用可认养、可可靠退出"]
    Recovery --> Complete["删除非目标实现，冻结产物，统一验收"]
```

| 领域 | 目标实现 |
|---|---|
| 身份 | Supervisor 的不可变启动记录；system 查询固定描述；Sandbox 不自注册或重定义归属 |
| system 服务 | 固定 sentry/gofer/未来 GPU 角色，直接返回专用 endpoint；公共进程壳不承担角色切换 |
| AIDL | 公开管理、可信 sentry scoped Host、全局内存能力、Sandbox 执行、工具探测各司其职 |
| Sandbox | 无管理 Binder、身份设置、注册、探测、prepared/cancel；仅 a64shim DBT 运行资源 |
| MemoryProbe | 独立 isolatedProcess；JNA/libc 固定 4KiB；一个任务/结果，退出后复用结果 |
| 认养 | 从可信 system/sentry 取得原有实例和子引用；不根据 Sandbox 自报信息授予身份 |
| 存储 | Kotlin Room/sqlite-framework 与 Go 连接共享 rosetta.db；卸载重装，不迁移 |
| 缓存 | sentry 管理本容器 opaque 内容；Publish ASharedMemory，Fetch 原 FD 和长度，原生 D-Bus |
| 宿主兼容 | FD 属性查询、membarrier 调用许可、零 flags 多段读写；gVisor 补丁先 review 再分别提交 |

| 必须不存在的实现 | 范围 |
|---|---|
| 通用自注册 | IWorkerRegistry、registerSystem/registerSandbox、给目标进程的登记 Binder |
| 无类型角色或重复身份配置 | ISystem.role、initialize 中身份副本、活进程切换角色或容器 |
| 探测会话 | per-sentry Client、Client 集合、open/close/cancel、预留 Sandbox、探测 WorkerLease |
| 探测加载执行框架 | MemoryProbe 的 a64shim/Go/UniFFI 绑定、Executor 或 native arena 初始化 |
| 旧缓存与交付旁路 | Binder/JNA 缓存回调、独立 courier、pipe 降级、全量源码扫描、通知协调 |
| 第三方私有修改 | godbus fork/replace/补丁、自建 wire framing 或业务 ACK |

运行资源仅有一个所有者；FD 的 dup、移交、关闭和映射解除明确。运行时后端不随重连改变。临时进程、未完成绑定、迟到回复与失败操作不能留下资源或污染新的实例。
