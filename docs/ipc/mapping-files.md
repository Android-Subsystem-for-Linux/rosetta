# 映射文件与 FD 关联

[文档目录](../README.md) · [同步边界](replication.md) · [总 review](../architecture/overview.md#sigstop--unix-datagram-优化-review) · [实施范围](../development/slow-cases.md#具体修改范围)

**直接利用上游 File/DataFD 和页引用约定；同步映射所需资源，不镜像整个宿主 FD 表。不修改 gVisor 树内，不新增提供者接口、替换计数或关闭通知。**

## 来源身份与已交付资源

```mermaid
flowchart LR
    Data["原 MapFile 输入<br/>File 对象 / DataFD / 映射权限"] --> S["Sentry hosted<br/>FileKey → 已交付资源"]
    S -->|"首次 / 能力升级"| Update["FilesUpdated + 必要 FD"]
    Update --> E["executor<br/>source_fd → descriptor_id → FD 引用"]
    S -->|"已确认且能力足够"| M["原 mmap 消息 / futex"]
    M --> E
    E --> Native["本地查表 / 宿主 mmap"]
```

| 名称 | 含义 |
|---|---|
| FileKey | Sentry 内的 `(memmap.File 对象, DataFD 数字)`；持有 Go 对象引用防止对象身份被复用，**不保证源 FD 仍打开**，不跨进程传指针 |
| source_fd | 原 DataFD 数字，保留原 mmap 参数；不能单独作为永久身份 |
| descriptor_id | 一份已交付 FD 引用的单调编号；不复用，不代表每次宿主 open/dup3 的版本 |
| access_mode | 对固定后的 FD 冷路径调用一次 F_GETFL 得到的访问模式，仅在 Sentry 内使用 |
| 底层内容身份 | 普通文件为 dev/inode 与偏移，用于 DBT 别名关联；不用于合并实际 FD，不新增内容哈希或 inode generation |

Sentry 维护映射资源与确认状态；executor 维护关联和实际 FD。映射与资源表共享同一 Arc 引用。不同打开描述即使指向同一 inode，也保留各自 FD；内容别名另外关联。

## 复用为什么成立

[原 AddressSpace.MapFile 约定](../../third_party/gvisor/pkg/sentry/platform/platform.go#L365)要求：映射存在期间，调用方持续持有对应页引用。[DataFD](../../third_party/gvisor/pkg/sentry/memmap/memmap.go#L516)的就绪等待原样保留。hosted 不额外 IncRef 页、不增加树内生命周期钩子。

当前提供者的 FD 在对象生命周期内固定。例外是 [Gofer 共享句柄升级](../../third_party/gvisor/pkg/sentry/fsimpl/gofer/gofer.go#L2252)：保留数字、由只读升级为同一文件的可读写打开描述；默认模式下上游明确允许并发只读映射继续使用旧描述。

因此，关联复用需要证明的是“此引用仍能完成本次映射”，无须复制每次等价的打开描述替换。相同 FileKey 的只读映射可以继续使用已交付只读引用；首次可写映射发现能力不足时，固定当前 FD 并更新关联。后续使用已确认可读写引用。

| 情况 | 行为 |
|---|---|
| 新 FileKey / 关联未确认 | 固定当前 FD、读取一次访问模式、交付并确认 |
| 同 FileKey，访问能力足够 | 直接原 mmap；无 dup、F_GETFL、fstat 或 FD RPC |
| 同 FileKey，只读引用遇到可写映射 | 冷路径重新固定当前 FD；能力升级后交付新引用并确认 |
| 当前 FD 仍不能写 | 不伪造可写能力，不循环重试；实际 mmap 保留真实 errno |
| FD 关闭后数字被别的来源复用 | 新 File 对象形成新 FileKey，先替换关联，不能误用旧 FD |
| 同对象返回不同 FD 数字 | 新 FileKey，按首次登记处理 |
| 写内容、扩容、打洞或更换偏移 | 使用同一底层文件，无 FD 更新；DBT 一致性沿原执行端机制 |

访问模式在一份打开描述上不能通过 F_SETFL 改成另一种模式，因此可在导入时记录；实际映射仍由宿主内核检查权限、seal 和其他限制。[F_GETFL / F_SETFL](https://man7.org/linux/man-pages/man2/F_SETFL.2const.html)

### 成立边界

当前 root/bind 的 Gofer 装配没有启用 overlayfs_stale_read，沿上游的默认文件一致性假设，不改变挂载选项。该选项处理的是**宿主 overlayfs 只读旧句柄与新句柄内容可能不同**，与 guest 是否存在 overlay 挂载不同。

活连接不执行 checkpoint/restore 或替换 Kernel。未来若引入上述选项、原地换成无关文件的来源或新的设备映射语义，须单独 review 来源适配；当前方案不声称覆盖未接入的语义，也不自行添加 fallback。完整源码依据见[调研证据](../../.tools/handoffs/slow-cases-20261010/state-sync-research.md)。

## FilesUpdated 参数

Sentry → executor，沿用 `/com/github/rosetta/Executor` 的 `com.github.rosetta.ExecutorControl`。

| 输入参数 | 类型 | 含义 |
|---|---|---|
| base_revision | 无符号 64 位整数 | 本连接上一次确认的文件更新序号 |
| revision | 无符号 64 位整数 | 应用本批后的序号 |
| descriptors | DescriptorImport 数组 | 本次首次导入的实际 FD 引用 |
| upsert | FileBinding 数组 | 新增或更换源 FD 关联 |
| removed | 无符号 64 位整数数组 | 删除关联的 source_fd |
| retired | 无符号 64 位整数数组 | 退役 descriptor_id，不撤销已存在映射 |
| fds | Unix 文件描述符数组 | 实际交付 FD；每批最多 64 个，不限制活跃资源总数 |

DescriptorImport：

| 字段 | 类型 | 含义 |
|---|---|---|
| descriptor_id | 无符号 64 位整数 | 已交付资源的唯一编号 |
| fd_index | 无符号 32 位整数 | 本批 fds 数组下标 |

FileBinding：

| 字段 | 类型 | 含义 |
|---|---|---|
| source_fd | 无符号 64 位整数 | 原 mmap 的 Sentry FD 数字 |
| descriptor_id | 无符号 64 位整数 | 已存在或本批导入的资源 |

| 返回值 | 类型 | 含义 |
|---|---|---|
| applied_revision | 无符号 64 位整数 | 已原子应用的文件更新序号 |

先准备所有 FD 和底层内容身份，再一次提交资源、关联、退役与序号。重复批次关闭重复收到的 FD；缺口和格式错误保留原状态。关联不得指向缺失或本批退役的资源。未知结果沿原控制连接失败处理，不猜测是否接管、不加入反向查询或原地重连。

## 顺序与引导

原 ExecutorBootstrap 增加 memoryDescriptorId 标量，与原 memoryFileId、同一 Binder FD 建立序号 0 的引导关联。没有新增 FD 或 AIDL 方法。

```mermaid
sequenceDiagram
    participant S as Sentry hosted
    participant E as executor
    S->>E: 原 attach + 引导关联
    S->>S: 原 DataFD 就绪等待
    S->>S: 原 syscallThreadMu 内查 FileKey / 访问能力
    opt 首次或能力不足且获得新引用
        S->>S: dup 当前 FD + 一次 F_GETFL
        S->>E: FilesUpdated
        E-->>S: 已应用序号
    end
    S->>E: 原 mmap 消息 / 原 futex
    E->>E: 本地查表 / 实际 mmap
    E-->>S: 原回复 / 真实 errno
    S->>S: 仅成功后更新资源使用量
```

不持目录锁等待 RPC。FD 更新与相关 mmap 使用原 syscallThreadMu 串行化；保留原 FD 数字、地址、长度、偏移、权限、消息布局、队列和 futex。冷路径 dup 原子取得旧或新描述；并发只读升级按上游现有等价性处理，不要求提供者额外加锁。

## 回收归我们自己的账本管理

```mermaid
flowchart TB
    Reply["既有 mmap / munmap 成功回复"] --> Track["hosted 私有区间索引<br/>映射范围 → descriptor_id"]
    Track --> Used{"仍有映射 / 在途请求？"}
    Used -->|有| Keep["保留引用，不按表大小淘汰"]
    Used -->|无| Idle["闲置缓存：simplelru<br/>初始最多 64 份可复用引用"]
    Idle --> Drop["超预算 / 旧资源被替代 / Release<br/>批量移除关联、退役资源"]
    Drop --> Last["最后引用释放才关闭 FD"]
```

- 私有索引只记录已成功的映射和使用量；MAP_FIXED、部分 unmap、匿名覆盖按受影响区间更新，失败不改变引用。用现有 google/btree，按 O(log N + 受影响区间数)处理，不逐页扫描或复制全表。
- 活跃与在途资源不受 64 份闲置预算限制。实际资源记录和来源身份在最后关联退役后删除，不维护额外淘汰历史或永久历史目录。
- 不监听 gVisor 源 FD 关闭。来源结束后，已交付 FD 最晚在闲置淘汰、地址空间 Release 或连接结束时释放；不能承诺宿主源关闭后立即回收。
- 64 是引用数量预算，不能保证被引用文件的字节占用很小。Release 在原 unmap 后批量退役非引导资源，空闲 stub 只保留运行必需的引导引用；再借出首次使用某来源可能增加一次 FD 交付。
- 引用回收按事件合并处理，不发逐页或逐 unmap RPC。映射与回收共享原 syscallThreadMu，不允许回收在途依赖。停止清空全部关联；缓存目录生命周期独立。

### 为什么保留闲置引用

常驻关联表负责复用仍在使用的资源；闲置缓存是在最后一个映射结束后，暂时保留同一份已收到的 FD，供同一来源再次映射。它不再 dup 一份 FD，也不复制文件内容。

```mermaid
flowchart LR
    A["映射来源 A"] --> U["A 的最后一个映射解除"]
    U --> I["原 FD 进入闲置缓存"]
    I --> H{"同一来源再次需要映射？"}
    H -->|"FD 仍在，能力足够"| Reuse["移回活跃集<br/>省去重新 dup 与 D-Bus 交付"]
    H -->|"已淘汰"| Import["重新交付并确认<br/>然后执行原 mmap"]
```

闲置缓存是减少重复交付的性能策略，不是正确性依赖。本轮已定位的主要损耗是活跃来源被逐次交付，常驻关联表本身即可消除；闲置保留对解除后再映射的额外收益尚待测量。代价是 FD 和底层资源的释放可能推迟，数量预算不能代替字节预算。

### 使用现成库管理闲置索引

选用 `github.com/hashicorp/golang-lru/v2/simplelru`，固定 `v2.0.7`。它是没有内部锁、后台任务或 TTL 的同步 LRU，支持淘汰回调、显式 Remove 和 Purge；实现直接复用库，不自写替换算法，不 fork 或复制库源码。[固定版本源码](https://github.com/hashicorp/golang-lru/blob/v2.0.7/simplelru/lru.go)

选择依据是本场景的借出/归还与同步回收接口，不以其他项目的 web-cache 跑分证明本产品最优。已核对 ARC、SIEVE、S3-FIFO、TinyLFU 类库的实现及生命周期成本；[比较证据](../../.tools/handoffs/slow-cases-20261010/cache-library-review.md)。

| 事件 | Table 与库的分工 |
|---|---|
| 活跃来源再次 MapFile | 直接使用已确认关联，不访问闲置缓存、不操作淘汰链表 |
| 从闲置集借出 | 先固定在途引用，再 Peek/Remove；同步回调看到在途标记，不安排资源退役 |
| 最后一个使用者结束 | 将同一已交付资源的 FileKey/descriptor_id 加入闲置索引，成为最近使用项 |
| 容量淘汰 | 回调只登记待退役 ID；不在回调中执行 D-Bus、关闭 FD、查询宿主或再次调用缓存 |
| 批量退役 | 离开缓存操作后经 FilesUpdated 确认；确认期间受原 syscallThreadMu 保护，不能提交依赖未知关联的 mmap |
| 再次使用待退役资源 | 批次冻结前取消该退役；冻结后不能修改在途批次，先完成确认，再按实际状态复用或重新交付 |
| Release / 断连 | 明确清空引用和索引；Release 的非引导资源退役仍通过原控制连接确认 |

库只保存来源身份与资源编号。实际 FD 继续由 executor 的 OwnedFd/Arc 持有，Sentry Table 管理使用量和确认状态；不让库成为 FD 所有者，也不在 Rust 再维护一套淘汰策略。

初始 64 只限制可复用的闲置索引，活跃/在途引用不计入。已安排退役、等待批量确认的 FD 仍可能短期存续，确认和最后引用释放后才实际关闭；不把数量上限当成字节预算或即时回收保证。没有 ARC 历史表、多算法运行框架、TTL、准入过滤器或后台缓存维护器。

## 清理与边界

新路径验证后删除 DeliverMappingFd、MappingDelivery 单次槽、逐 mmap 交付/fstat和按 inode 合并实际 FD。别名判断改用独立底层内容身份，必须保留同文件不同权限引用之间的代码失效关联，不仅删除原去重代码。

只调整现有 hosted / a64shim 接入。gVisor 树内、LISAFS、systrap ABI、暂停/代码失效策略、W^X、assets-only、普通 UID/512 Worker、真实宿主错误保持既定边界。实施后用 API26/36 的实际 FD 与原测试 ELF 验证；静态方案不等于性能或 baseline 已通过。
