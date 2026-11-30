# 映射文件与 FD 关联

[文档目录](../README.md) · [映射控制](executor-control.md) · [术语表](../guide/glossary.md)

Sentry 和 executor 位于不同进程，映射文件前需要关联两边的文件句柄。协议复用上游 File/DataFD 的引用约定，只交付实际映射需要的资源。

## 来源身份与已交付资源

FD 数字只在当前进程中有意义。这里通过 FilesUpdated 先交付实际文件引用，再让 systrap 原有的 mmap 消息引用它；两种编号与所有权见下表。

```mermaid
flowchart TB
    Data["原 MapFile 输入<br/>File 对象 / DataFD / 映射权限"] --> S["Sentry hosted<br/>FileKey → 已交付资源"]
    S -->|"首次 / 能力升级"| Update["FilesUpdated + 必要 FD"]
    Update --> E["executor<br/>source_fd → descriptor_id → FD 引用"]
    S -->|"已确认且能力足够"| M["原 mmap 消息 / futex"]
    M --> E
    E --> Native["本地查表 / 宿主 mmap"]
```

| 名称 | 含义 |
|---|---|
| FileKey | Sentry 内的 `(memmap.File 对象, DataFD 数字)`（代码中的 `files.fileKey`）；持有 Go 对象引用防止对象身份被复用，**不保证源 FD 仍打开**，不跨进程传指针 |
| source_fd | 原 DataFD 数字，保留原 mmap 参数；不能单独作为永久身份 |
| descriptor_id | 一份已交付 FD 引用的单调编号；不复用，不代表每次宿主 open/dup3 的版本 |
| access_mode | 对固定后的 FD 冷路径调用一次 F_GETFL 得到的访问模式，仅在 Sentry 内使用 |
| 底层内容身份 | 普通文件为 dev/inode 与偏移，用于 DBT 别名关联；不用于合并实际 FD，不新增内容哈希或 inode generation |

Sentry 维护映射资源与确认状态；executor 维护关联和实际 FD。映射与资源表共享同一 Arc 引用。不同打开描述即使指向同一 inode，也保留各自 FD；内容别名另外关联。

## 复用为什么成立

[原 AddressSpace.MapFile 约定](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/pkg/sentry/platform/platform.go#L365)要求：映射存在期间，调用方持续持有对应页引用。[DataFD](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/pkg/sentry/memmap/memmap.go#L516)的就绪等待原样保留。hosted 不额外 IncRef 页、不增加树内生命周期钩子。

当前提供者的 FD 在对象生命周期内固定。例外可参照[上游 Gofer 共享句柄升级](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/pkg/sentry/fsimpl/gofer/gofer.go#L2194)：保留数字、由只读升级为同一文件的可读写打开描述；默认模式下上游明确允许并发只读映射继续使用旧描述。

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

当前 root/bind 的 decorfs 装配没有启用 overlayfs_stale_read，沿上游的默认文件一致性假设，不改变挂载选项。该选项处理的是**宿主 overlayfs 只读旧句柄与新句柄内容可能不同**，与 guest 是否存在 overlay 挂载不同。

活连接不跨 checkpoint/restore 存续：保存前内核撤销指向宿主文件和 `/dev/shim` memfd 的映射，恢复的地址空间由新 executor 承载，经本协议重新取得映射 FD（见 [checkpoint 与 restore](../runtime/checkpoint.md)）。未来若引入上述选项、原地换成无关文件的来源或新的设备映射语义，须单独 review 来源适配；当前方案不声称覆盖未接入的语义，也不自行添加 fallback。

executor 固定映射前检查文件的页大小。Linux 的 hugetlbfs inode 块大小等于所属挂载的大页大小，只有块大小超过宿主页时才需要用 `fstatfs` 识别并拒绝这种文件，以免内核把映射扩大到预留区间之外。普通页大小的 AppFuse 文件可以直接映射，即使其服务端没有实现 `FUSE_STATFS`。[Linux hugetlbfs 块大小设置](https://github.com/torvalds/linux/blob/v6.12/fs/hugetlbfs/inode.c#L1396)

## FilesUpdated 参数

Sentry → executor，使用 `/com/github/rosetta/Executor` 的 `com.github.rosetta.ExecutorControl`。

| 输入参数 | 类型 | 含义 |
|---|---|---|
| base_revision | 无符号 64 位整数 | 本连接上一次确认的文件更新序号 |
| revision | 无符号 64 位整数 | 应用本批后的序号 |
| descriptors | DescriptorImport 数组 | 本次首次导入的实际 FD 引用 |
| upsert | Binding 数组 | 新增或更换源 FD 关联 |
| removed | 无符号 64 位整数数组 | 删除关联的 source_fd |
| retired | 无符号 64 位整数数组 | 退役 descriptor_id，不撤销已存在映射 |
| fds | Unix 文件描述符数组 | 实际交付 FD；每批最多 64 个，不限制活跃资源总数 |

DescriptorImport：

| 字段 | 类型 | 含义 |
|---|---|---|
| descriptor_id | 无符号 64 位整数 | 已交付资源的唯一编号 |
| fd_index | 无符号 32 位整数 | 本批 fds 数组下标 |

Binding(`files.Binding`)：

| 字段 | 类型 | 含义 |
|---|---|---|
| source_fd | 无符号 64 位整数 | 原 mmap 的 Sentry FD 数字 |
| descriptor_id | 无符号 64 位整数 | 已存在或本批导入的资源 |

| 返回值 | 类型 | 含义 |
|---|---|---|
| applied_revision | 无符号 64 位整数 | 已原子应用的文件更新序号 |

先准备所有 FD 和底层内容身份，再一次提交资源、关联、退役与序号。重复批次关闭重复收到的 FD；缺口和格式错误保留原状态。关联不得指向缺失或本批退役的资源。未知结果沿原控制连接失败处理，不猜测是否接管、不加入反向查询或原地重连。

接收端只在本批包含资源退役时遍历现有关联，检查是否仍有引用指向待退役资源；纯导入或关联更新跳过该遍历。

## 顺序与引导

ExecutorBootstrap 的 memoryDescriptorId 标量，与原 memoryFileId、同一 Binder FD 建立序号 0 的引导关联。没有新增 FD 或 AIDL 方法。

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

## 引用与回收

```mermaid
flowchart TB
    Reply["既有 mmap / munmap 成功回复"] --> Track["hosted 私有区间索引<br/>映射范围 → descriptor_id"]
    Track --> Used{"仍有映射 / 在途请求？"}
    Used -->|有| Keep["保留引用"]
    Used -->|无| Idle["一份实际闲置缓存<br/>容量和保留集合随负载调整"]
    Usage["executor 进程 FD 余量"] --> Budget["资源上限"]
    Budget --> Idle
    Idle --> Pending["超预算 / 已被替代<br/>登记待退役资源"]
    Pending --> Batch["与必要交付合批<br/>数量 / 年龄 / Release 时确认"]
    Batch --> Last["确认退役，最后引用释放才关闭 FD"]
```

私有区间索引只记录已成功的映射和使用量；MAP_FIXED、部分 unmap、匿名覆盖按受影响区间更新，失败不改变引用。沿用 google/btree，成本为 O(log N + 受影响区间数)。活跃、在途和引导引用均不参与闲置淘汰。

Sentry 管理身份、使用量和确认状态；实际 FD 只由 executor 的 OwnedFd/Arc 持有。闲置复用沿用同一份已交付 FD，不复制内容、FD 或页引用。源 FD 关闭不触发额外通知；底层资源按最后 FD/映射释放回收，闲置引用数量不能代替文件字节预算。

闲置容量、保留策略与批量退役的规则见[映射 FD 缓存](mapping-cache.md)。

## 边界

映射只有这一条交付路径：没有逐 mmap 的单次 FD 交付、待用槽、逐映射 fstat，也不按 inode 合并实际 FD。DBT 的别名判断使用独立的底层内容身份，同一文件不同权限的引用之间仍保留代码失效关联。

实现只在 hosted 接入与执行端里；gVisor 公共接口、decorfs 与 systrap ABI 不因此改变（[systrap 规则](../gvisor/systrap.md#规则)）。
