# 一次性内存探测

[总览](target-architecture.md) · [AIDL](aidl-architecture.md) · [兼容](host-compatibility.md)

**MemoryProbeService 是独立 isolatedProcess 工具，使用现有 JNA 直调 libc；不加载 a64shim、Go 或 UniFFI 绑定。**

```mermaid
flowchart TB
    Need["首次需要后端"] --> One["Supervisor：唯一进行中任务"]
    One --> Bind["临时绑定 MemoryProbeService"]
    Bind --> MF["接收普通 memfd<br/>JNA mmap：固定 4KiB / RW / MAP_SHARED"]
    MF --> Write["读取标记、写回、munmap、关闭 FD"]
    Write --> Result{"发送端确认共享写回？"}
    Result -->|"是"| Native["MEMFD"]
    MF -->|"明确不支持 / 拒收，接收方存活"| File["普通文件 + unlink<br/>同样验证映射写回"]
    File --> Disk["UNLINKED_FILE"]
    Native --> Exit["关闭资源、解绑、等待工具进程退出"]
    Disk --> Exit
    Exit --> Cache["只缓存完成结果"]
    Cache --> Runtime["所有后续运行实例使用该结果"]
```

| 工具内容 | 目标 |
|---|---|
| 依赖 | Android Service / Binder / PFD、已有 JNA、系统 libc |
| 原生调用 | 仅固定映射的 mmap / munmap 和映射字节读写；错误返回 errno |
| 输入 | 一个原始 FD；不接收路径、容器身份、管理 Binder、任意映射地址或字节数 |
| 资源 | 一个局部 ServiceConnection；无 Client 集合、Worker 台账、池或常驻线程 |
| 退出 | 成功、失败、超时、Supervisor 结束都释放；最后解绑后工具进程退出 |

```mermaid
sequenceDiagram
    participant S as 首个真实 sentry
    participant K as Supervisor
    participant P as MemoryProbe · JNA/libc
    S->>S: Go 创建普通 memfd 测试样本
    S->>K: resolveMemoryBackend(sample)
    K->>P: 临时绑定并传原 FD
    P->>P: mmap → 读写 → munmap → 关 FD
    P-->>K: errno
    K->>K: 确认写回；必要时验证普通文件 + unlink
    K->>P: 解绑，进程退出
    K-->>S: 固定 MemoryBackend
    Note over K: 并发首次启动共享同一任务；后续下发缓存结果
```

样本由可信 sentry 创建，保留实际生产者的 FD 来源。Supervisor 只转交/确认 FD 和创建普通文件候选，不加载 Go/Rust。只缓存成功结果；死亡、超时和未知错误不当成兼容性降级。重连可从可信 sentry 接回已验证结果，正在使用的后端不变。

| 数据对象 | 后端 |
|---|---|
| systrap 共享区 | 普通 memfd；需要降级时普通文件 FD + unlink |
| guest / tmpfs MemoryFile | 同上；普通文件标 DiskBackedFile=true、DecommitOnDestroy=false |
| Publish 临时缓存内容 | 所有版本统一 ASharedMemory_create |
| Fetch | 已有内容 FD + offset/length，不新建共享内存 |

不用 NDK 后端、readlink 或 SDK 推断跨 isolated 的 memfd 能力。普通文件不能打洞时沿用清零回退，未回收的磁盘块保留到最后 FD/映射关闭。JNA 原生地址只在工具内部使用，绝不通过 Binder 传指针。
