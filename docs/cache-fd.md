# 缓存 FD 生命周期

[总览](target-architecture.md) · [完整接口字段](cache-dbus-protocol.md) · [存储](cache-storage.md) · [内存文件范围](memory-files.md)

**内容 Store 的生产者创建临时内容，Load 返回已有 FD 与逻辑长度。配置 Ledger 全量 / CacheUpdated 增量使用结构化参数，不传 FD；详见 [配置同步 review](cache-configuration-review.md)。本页采用已批准的目标接口。**

```mermaid
flowchart TB
    Bytes["已完成的缓存包"] --> Create["所有系统版本：<br/>ndk 0.9 SharedMemory.create"]
    Create --> Write["mmap 写入"]
    Write --> Unmap["解除自身所有写映射"]
    Unmap --> Read["set_prot READ"]
    Read --> Store["Store：FD + 每包 offset / length"]
    Store --> Own["sentry 接管引用、登记范围、立即回复"]
    Own -.后台.-> Disk["完整正式文件 → 共享 DB 记录"]
```

NDK 自行选择底层 ashmem/memfd。限制只读不影响已有写映射，因此发布前必须解除自身写映射；生产者遵守不可变约定。内容是本容器可丢弃的加速数据，不赋予生产者管理权限；服务按协议限制范围，不执行收到的机器码。创建、写入和只读限制直接调用原生 NDK，不走 ART/Binder 缓存回调。

```mermaid
sequenceDiagram
    participant C as Rust 缓存线程
    participant S as sentry
    participant D as 正式缓存文件
    C->>S: Load 精确包的批量 key
    alt 尚未落盘
        S->>S: dup Store 内容 FD，使用已登记长度
    else 已落盘
        S->>D: 打开原始 O_RDONLY 文件
        D-->>S: 正式文件 FD
    end
    S-->>C: FD + offset + length
    C->>C: 按返回范围 pread / 只读 mmap
    C->>C: 后台解码，准备本地发射物
    C->>C: 用完关闭 FD / 解除映射
```

| 字段 | 含义 |
|---|---|
| fd_index | 返回 FD 数组的下标，D-Bus 库交付接收进程自己的 FD |
| offset | 本包在该内容对象中的字节起点 |
| length | **本包的逻辑字节数**；客户端唯一的长度依据 |

客户端不查询 fstat.size、NDK 大小或 FD 类型。mmap 向下对齐 offset 后取实际范围；length=0 直接得到空内容，不做零长度 mmap。短读/解码失败按 miss/损坏包处理。Load 不创建共享内存或内容副本，协议显式携带逻辑长度。

服务只在 Store 接纳时取得容量，保存每包范围；pending Load 不重复查询容量。正式文件长度使用登记和恢复元数据。逻辑空内容的 NDK 区域至少 1 字节，Entry.length 仍为零。

```mermaid
flowchart TB
    Producer["生产者 FD：持有到调用结束"] --> Adopt["Store 独立持有内容引用"]
    Adopt --> Reply["普通 MethodReply 发送期间持有回复 FD"]
    Reply --> Reader["接收端持有不可变内容引用"]
    Adopt --> Release["落盘 / 删除 / 停止后释放 pending 引用"]
    Reader --> Done["用完关闭；淘汰不撤销已有内容引用"]
```

CLOEXEC、迟到回复、取消和断线均关闭无人接管的 FD。缓存可丢弃任务，不让 guest 等待落盘。标准 godbus/zbus 的 FD 传输不增加私有 framing、额外 ACK 或第三方补丁。
