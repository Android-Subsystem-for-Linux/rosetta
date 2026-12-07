# 共享内存字节流

[Binder](binder.md) · [runsc 输出转发](runsc-stream.md) · [内存文件](../runtime/memory.md)

`SharedByteStream`（`com.github.rosetta.worker.parcel.SharedByteStream`，位于 `framework/worker/runtime`）是通用框架的大块顺序输出接口。UI、runsc 接入层与任意角色均可经 AIDL 传递同一种可关闭的 Parcelable。生产者包括 guest 文件读取、Sentry 栈输出、Go 性能采集和指标导出。

```mermaid
flowchart LR
    S["Sentry Go 生产者"] -->|"逐槽写入"| M["固定大小的 memfd"]
    M -->|"按偏移读取"| R["Android SharedByteStream"]
    S <-->|"发布、归还、终态"| C["Unix 控制 socket"]
    C <--> R
    R --> UI["UI"]
    R --> P["Provider"]
    P -->|"既有 gRPC"| CLI["devtools runsc"]
```

## 交付与读取

Parcel 传递 memfd、控制 socket 读端以及容量和槽大小。Binder 返回值把本层 FD 转给接收方，Supervisor 转交完整对象。流在第一次读取前可以转交，最后的接收方独占消费并负责关闭。

Sentry 可以把 Go Reader 的字节直接读入共享映射，也可以把写给 Go Writer 的字节复制入同一组槽。当前每流 8 个 16 KiB 槽，槽大小与 runsc 的输出分块一致。Kotlin 通过公开的 `FileChannel.read(buffer, offset)` 读取已发布的数据并推进缓冲区位置。UI 可以重复调用 `read()`，或用 `copyTo(OutputStream)` 逐块交付到文件。关闭消费端会释放它的两个 FD；共享页随最后的 FD 和映射释放。

## 发布与终态

控制消息由 `contracts/proto/rosetta/hosted/stream.proto`（独立 JVM 目标 `//contracts/proto:stream_proto_jvm`，零 gRPC 依赖）定义，使用长度前缀 Protobuf。两端都按槽序读取，游标由各端自己维护。

| 消息 | 语义 |
|---|---|
| `ready_bytes` | Go 写完槽后发布有效字节数 |
| `consumed` | Kotlin 读完该槽才归还它。环满时写端等待归还，空环时读端等待下一次发布 |
| `finished` | 排在最后一次发布之后。空字符串表示正常 EOF，其他值是生产者的错误 |

生产者等待最后的槽归还后关闭控制端。消费者读到成功终态时 `read()` 返回 `-1`，生产者错误或终态前断连会抛出异常。CLI 先发送已读取的字节，再发送错误和退出码。

消费者关掉控制 FD 时，Sentry 取消本次生产。文件读取占用 guest VFS 引用期间不持有运行时控制锁，等待空槽和等待 guest VFS 都能响应取消。checkpoint 和容器关闭先结束正在读取的 guest 文件，再保存或释放内核。栈输出的生命周期由 Sentry 进程持有。
