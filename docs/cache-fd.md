# 缓存 FD 生命周期

[接口字段](cache-dbus-protocol.md) · [存储](cache-storage.md) · [内存文件](memory-files.md)

**Store 创建完成后封印的 memfd；Load 返回已有 FD 与逻辑长度。Ledger / CacheUpdated 使用结构化参数，不传 FD。**

```mermaid
flowchart TB
    Bytes["已完成缓存包"] --> Create["memfd_create<br/>CLOEXEC + ALLOW_SEALING"]
    Create --> Write["写入完整内容 / 逻辑长度"]
    Write --> Unmap["解除全部自身可写共享映射"]
    Unmap --> Seal["F_ADD_SEALS<br/>WRITE + GROW + SHRINK + SEAL"]
    Seal --> Store["Store：FD + 各包 offset/length"]
    Store --> Own["Sentry 接管引用 / 登记 / 立即回复"]
    Own -.后台.-> Disk["完整正式文件 → 共享 DB"]
```

缓存 payload 只含完成的不可变字节；seal 成功后才可 Store，失败关闭 FD 并丢弃该次缓存保存，guest 本地翻译继续。动态 guest/systrap MemoryFile 不封印。空内容的 memfd 可以为零字节，协议 length=0，不继承 ashmem 的最小区域要求。[memfd 与 seals](https://man7.org/linux/man-pages/man2/memfd_create.2.html)

Rust 在 runtime::sys 使用已有原生文件 API；不经 ART/Binder，不创建 NDK SharedMemory 或宿主临时内容副本。通用客户端可提供自己保证不可变的只读普通文件；服务仍只在接纳时检查容量和范围，不逐字比较、不强制新的租约或 FD 类型检验框架。

```mermaid
sequenceDiagram
    participant C as Rust 缓存后台
    participant S as sentry
    participant D as 正式缓存文件
    C->>S: Load 精确 key
    alt pending
        S->>S: dup 已接管 memfd，使用登记长度
    else 已落盘
        S->>D: 打开原始 O_RDONLY 文件
        D-->>S: 原正式文件 FD
    end
    S-->>C: FD + offset + length
    C->>C: 后台 pread/只读映射、解码和准备
    C->>C: 用完关闭 FD / 解除映射
```

| 字段 | 含义 |
|---|---|
| fd_index | 接收 FD 数组下标，接收方持有自己的 FD |
| offset | 本包在该内容中的字节起点 |
| length | 本包逻辑字节数；客户端唯一长度依据 |

Load 不创建 memfd 或内容副本，不重新封印已有正式文件。客户端不查询 fstat/NDK 大小/readlink；零长度不 mmap，非对齐 offset 按正常页对齐处理，短读/解码失败按 miss。

```mermaid
flowchart LR
    Producer["生产者 FD<br/>持有到调用结束"] --> Pending["Store 独立内容引用"]
    Pending --> Reply["发送回复期间保留 FD"]
    Reply --> Reader["读取者不可变引用"]
    Pending --> Release["落盘 / 删除 / 停止后释放"]
    Reader --> Done["读完关闭<br/>淘汰不撤销已有引用"]
```

CLOEXEC、取消、迟到回复、断线均关闭无人接管的 FD。标准 godbus/zbus 传输，无私有 framing、ACK 或库补丁。业务分区不等于同 UID 内核安全隔离，见[安全边界](executor-security.md)。
