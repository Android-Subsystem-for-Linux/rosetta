# 一次性内存探测

[角色](process-roles.md) · [AIDL](aidl-architecture.md) · [记录](process-records.md) · [FD后端清单](memory-files.md)

**probe 是 Sandbox 的一次性角色。并发请求只启动一个操作，结束后进程退出，后续复用已完成结果；一个等待者取消不取消其他等待者需要的共享操作。**

```mermaid
flowchart TB
    Need["首次需要内存后端"] --> One["HostPlatform：合并并发请求"]
    One --> M["SandboxManager<br/>sandboxes + probes / OperationId"]
    M --> P["SandboxService → ProbeRole / IProbe"]
    P --> Test["原 memfd：固定 4KiB 共享映射写回"]
    Test --> Choice{"结果"}
    Choice -->|"通过"| MF["MEMFD"]
    Choice -->|"明确兼容拒绝且接收方存活"| F["普通文件 FD + unlink<br/>同样验证共享写回"]
    F --> UF["UNLINKED_FILE"]
    Choice -->|"未知失败 / 死亡 / 超时"| Fail["失败，不缓存降级结果"]
    MF --> End["关闭 FD / stop / 解绑 / 确认死亡"]
    UF --> End
    Fail --> End
    End --> Cache["成功才缓存结果"]
```

| 项目 | 契约 |
|---|---|
| 宿主/记录 | SandboxManager 选 Sandbox 组件；sandboxes/probes，无伪容器或父 sentry |
| 依赖 | Binder/PFD、已有 JNA、系统 libc；不加载 a64shim、Go、UniFFI |
| 输入与动作 | 一个原 FD；固定 4KiB RW/MAP_SHARED；mmap、读标记、写回、munmap、关闭；返回 errno |
| 生命周期 | 一次操作最多测试两个候选；成功、失败、取消、超时均回收；不常驻、不入 executor 池 |
| 能力 | 无路径、任意内存大小、guest、缓存、管理 Binder 或回调集合 |

```mermaid
sequenceDiagram
    participant S as 首个可信 sentry
    participant C as Supervisor / HostPlatform
    participant M as SandboxManager
    participant P as Sandbox / probe
    S->>S: 创建真实普通 memfd 样本
    S->>C: resolveMemoryBackend(sample)
    C->>M: launchProbe(OperationId)
    M-->>C: IProbe
    C->>P: testSharedFile(原 FD)
    P-->>C: errno / 原 FD 共享写回
    C->>C: 核对写回；必要时测试普通文件
    C->>M: 停止并确认 probe 死亡
    C-->>S: 固定 MemoryBackend
```

样本保留真实生产者FD来源，Supervisor不加载Go/Rust。共享操作独立持有样本FD并属于Supervisor作用域，调用者只等待结果；单个等待者取消不撤销共享操作。操作自身失败、超时或Supervisor主动关闭才执行取消/回收，不按sentry创建Client集合。

[HostPlatformTest](../app/src/androidTest/java/com/github/rosetta/app/HostPlatformTest.kt) 用真实 isolated probe 验证等待者中断、绑定拒收、未知错误、连接超时与作用域关闭；控制的只是 Android 连接回调的到达时机。失败不缓存后端，晚到的 Binder 仍须停止，实际死亡后释放组件和样本 FD。

首个executor出生前完成探测，不预留专用probe组件或executor地址空间；组件紧张按 [空闲回收](executor-reuse.md) 处理。

结果留在 Supervisor 内存；更替时可从可信存活 sentry 接回已验证值，运行实例后端不变。旧未完成 probe 清理后重试；probes 行不是跨系统升级的能力缓存。

| 对象 | 后端 |
|---|---|
| systrap 共享区、guest/tmpfs MemoryFile | 普通 memfd；真实跨 isolated 探测失败才普通文件 FD + unlink |
| Publish 内容 | 所有版本 ASharedMemory_create |
| Fetch | 已有内容 FD + offset/length，不创建共享内存 |

不通过 NDK 后端、readlink 或 SDK 推断 memfd 能否传入 isolated。

普通文件样本由 [MemoryFiles](memory-file-cleanup-review.md) 创建：优先 O_TMPFILE；有名降级与 Sentry 共用 flock，成功 unlink 后才扩容、写标记和传 FD。Supervisor 在恢复和新探测前清理专用命名残留。
