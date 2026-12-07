# 映射文件协议与 FD 闲置缓存

[文档目录](../../README.md) · [Executor 通道](executor-channel.md) · [systrap 接缝](../kernel/systrap.md) · [术语表](../../guide/glossary.md)

Sentry 与 executor 位于不同进程，映射文件前需要关联两边的文件句柄。协议复用上游 `File`/`DataFD` 的引用约定，只交付实际映射需要的资源，并在映射结束后基于自适应模型保留少量已交付 FD，避免频繁重复传递。

---

## 来源身份与已交付资源

FD 数字只在当前进程中有意义。Sentry 通过 D-Bus `FilesUpdated` 先交付实际文件引用，再让 systrap 原有的 `mmap` 消息引用它。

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
| `FileKey` | Sentry 内的 `(memmap.File 对象, DataFD 数字)`（代码中的 `files.fileKey`）；持有 Go 对象引用防止对象身份被复用，**不保证源 FD 仍打开**，不跨进程传指针 |
| `source_fd` | 原 `DataFD` 数字，保留原 `mmap` 参数；不能单独作为永久身份 |
| `descriptor_id` | 一份已交付 FD 引用的单调编号；不复用，不代表每次宿主 `open`/`dup3` 的版本 |
| `access_mode` | 对固定后的 FD 冷路径调用一次 `F_GETFL` 得到的访问模式，仅在 Sentry 内使用 |
| 底层内容身份 | 普通文件为 dev/inode 与偏移，用于 DBT 别名关联；不用于合并实际 FD，不新增内容哈希或 inode generation |

Sentry 维护映射资源与确认状态；executor 维护关联和实际 FD。映射与资源表共享同一 `Arc` 引用。不同打开描述即使指向同一 inode，也保留各自 FD；内容别名另外关联。

### 复用为什么成立

[原 AddressSpace.MapFile 约定](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/pkg/sentry/platform/platform.go#L365)要求：映射存在期间，调用方持续持有对应页引用。[DataFD](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/pkg/sentry/memmap/memmap.go#L516) 的就绪等待原样保留。hosted 不额外 `IncRef` 页、不增加树内生命周期钩子。

当前提供者的 FD 在对象生命周期内固定。例外可参照[上游 Gofer 共享句柄升级](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/pkg/sentry/fsimpl/gofer/gofer.go#L2194)：保留数字、由只读升级为同一文件的可读写打开描述；默认模式下上游明确允许并发只读映射继续使用旧描述。

因此，关联复用需要证明的是“此引用仍能完成本次映射”，无须复制每次等价的打开描述替换。相同 `FileKey` 的只读映射可以继续使用已交付只读引用；首次可写映射发现能力不足时，固定当前 FD 并更新关联，后续使用已确认可读写引用。

| 情况 | 行为 |
|---|---|
| 新 `FileKey` / 关联未确认 | 固定当前 FD、读取一次访问模式、交付并确认 |
| 同 `FileKey`，访问能力足够 | 直接原 `mmap`；无 `dup`、`F_GETFL`、`fstat` 或 FD RPC |
| 同 `FileKey`，只读引用遇到可写映射 | 冷路径重新固定当前 FD；能力升级后交付新引用并确认 |
| 当前 FD 仍不能写 | 不伪造可写能力，不循环重试；实际 `mmap` 保留真实 errno |
| FD 关闭后数字被别的来源复用 | 新 `File` 对象形成新 `FileKey`，先替换关联，不能误用旧 FD |
| 同对象返回不同 FD 数字 | 新 `FileKey`，按首次登记处理 |
| 写内容、扩容、打洞或更换偏移 | 使用同一底层文件，无 FD 更新；DBT 一致性沿原执行端机制 |

访问模式在一份打开描述上不能通过 `F_SETFL` 改成另一种模式，因此可在导入时记录；实际映射仍由宿主内核检查权限、seal 和其他限制（[F_GETFL / F_SETFL](https://man7.org/linux/man-pages/man2/F_SETFL.2const.html)）。

### 成立边界

- 当前 root/bind 的 decorfs 装配没有启用 `overlayfs_stale_read`，沿上游的默认文件一致性假设，不改变挂载选项。该选项处理的是**宿主 overlayfs 只读旧句柄与新句柄内容可能不同**，与 guest 是否存在 overlay 挂载不同。
- 活连接不跨 checkpoint/restore 存续：保存前内核撤销指向宿主文件和 `/dev/shim` memfd 的映射，恢复的地址空间由新 executor 承载，经本协议重新取得映射 FD（见 [checkpoint 与 restore](../kernel/checkpoint.md)）。
- executor 固定映射前检查文件的页大小。Linux 的 hugetlbfs inode 块大小等于所属挂载的大页大小，只有块大小超过宿主页时才需要用 `fstatfs` 识别并拒绝这种文件，以免内核把映射扩大到预留区间之外。普通页大小的 AppFuse 文件可以直接映射，即使其服务端没有实现 `FUSE_STATFS`（[Linux hugetlbfs 块大小设置](https://github.com/torvalds/linux/blob/v6.12/fs/hugetlbfs/inode.c#L1396)）。

---

## `FilesUpdated` 参数与顺序

Sentry → executor，使用 `/com/github/rosetta/Executor` 的 `com.github.rosetta.ExecutorControl.FilesUpdated`。

| 输入参数 | 类型 | 含义 |
|---|---|---|
| `base_revision` | `uint64` | 本连接上一次确认的文件更新序号 |
| `revision` | `uint64` | 应用本批后的序号 |
| `descriptors` | `DescriptorImport` 数组 | 本次首次导入的实际 FD 引用（每项含唯一 `descriptor_id: uint64` 与本批 `fds` 下标 `fd_index: uint32`） |
| `upsert` | `Binding` 数组 | 新增或更换源 FD 关联（每项含 `source_fd: uint64` 与已存在或本批导入的 `descriptor_id: uint64`） |
| `removed` | `uint64` 数组 | 删除关联的 `source_fd` |
| `retired` | `uint64` 数组 | 退役 `descriptor_id`，不撤销已存在映射 |
| `fds` | Unix FD 数组 | 实际交付 FD；每批最多 64 个，不限制活跃资源总数 |

返回值为 `applied_revision: uint64`（已原子应用的文件更新序号）。

接收端先准备所有 FD 和底层内容身份，再一次提交资源、关联、退役与序号。重复批次关闭重复收到的 FD；缺口和格式错误保留原状态。关联不得指向缺失或本批退役的资源。未知结果沿原控制连接失败处理，不猜测是否接管、不加入反向查询或原地重连。接收端只在本批包含资源退役时遍历现有关联，检查是否仍有引用指向待退役资源；纯导入或关联更新跳过该遍历。

`ExecutorBootstrap` 的 `memory_descriptor_id` 标量与原 `memory_file_id`、同一 Binder FD 建立序号 0 的引导关联，没有新增 FD 或 AIDL 方法。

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
        E-->>S: applied_revision
    end
    S->>E: 原 mmap 消息 / 原 futex
    E->>E: 本地查表 / 实际 mmap
    E-->>S: 原回复 / 真实 errno
    S->>S: 仅成功后更新资源使用量
```

不持目录锁等待 RPC。FD 更新与相关 `mmap` 使用原 `syscallThreadMu` 串行化；保留原 FD 数字、地址、长度、偏移、权限、消息布局、队列和 futex。冷路径 `dup` 原子取得旧或新描述；并发只读升级按上游现有等价性处理，不要求提供者额外加锁。

---

## 引用跟踪与闲置缓存回收

```mermaid
flowchart TB
    Reply["既有 mmap / munmap 成功回复"] --> Track["hosted 私有区间索引<br/>映射范围 → descriptor_id"]
    Track --> Used{"仍有映射 / 在途请求？"}
    Used -->|有| Keep["保留引用"]
    Used -->|无| Idle["闲置引用集合<br/>容量与策略随负载自适应"]
    Usage["executor FdSnapshot 余量"] --> Budget["资源上限"]
    Budget --> Idle
    Idle --> Pending["超预算 / 已被替代<br/>登记待退役 ID"]
    Pending --> Batch["FilesUpdated 合批确认<br/>数量 / 年龄 / Release / 压力触发"]
    Batch --> Last{"最后一个引用？"}
    Last -->|是| Close["关闭 FD"]
    Last -->|否| Wait["等待映射或 DBT 读取者释放"]
```

私有区间索引只记录已成功的映射和使用量；`MAP_FIXED`、部分 `unmap`、匿名覆盖按受影响区间更新，失败不改变引用。沿用 `google/btree`，成本为 `O(log N + 受影响区间数)`。活跃、在途和引导引用均不参与闲置淘汰。

Sentry 管理身份、使用量和确认状态；实际 FD 只由 executor 的 `OwnedFd`/`Arc` 持有。闲置复用沿用同一份已交付 FD，不复制内容、FD 或页引用。缓存模型只预测应该保留哪些闲置引用，不拥有实际 FD；退役是从资源表移除引用，底层文件仍可能被现有映射或 DBT 读取者持有，因此退役不等于立即关闭。

### 容量与保留集合如何自适应

初始目标为 64 份闲置引用，真实上限来自 [`FdSnapshot`](executor-channel.md#fdsnapshot)：

$$\text{limit} = \max(0,\; \text{current\_idle} + \text{fd\_soft\_limit} - \text{open\_fd\_count} - \text{fd\_reserve})$$

余量由执行端在通知中声明。快照包含活跃、待退役、ART 等进程内 FD，也包含资源表退役后仍被 `Arc` 持有的 FD；不能用资源表条目数代替实际占用。采样是余量提示，实际 `dup`/`mmap` 仍返回真实宿主错误。

| 状态 | 职责与边界 |
|---|---|
| 实际闲置索引 | 使用 `simplelru` 保存全局闲置顺序；只有一份实际引用集合 |
| 精确保留模型 | 固定 LRU 与 LIRS 两种策略中的当前选择；保存统计指纹，不拥有 FD |
| 影子模型 | 以倍数容量展开至资源上限，保留仍合法的当前目标容量，比较近期预测命中；每个候选只保留最多 256 个采样驻留键和同规模非驻留历史 |
| 有界历史 | 保留最近 8192 个统计指纹，供容量变化或策略切换时初始化元数据；不预取 FD |
| 退役索引 | 非目标集合的闲置引用按最老优先淘汰；使用堆定位，避免每次淘汰扫描全体闲置资源 |

LRU 优先近期访问；LIRS（Low Inter-reference Recency Set）保留重复引用较稳定的来源，并用小队列接纳近期来源。两种策略及候选容量固定在 `Table` 内，大候选按统计指纹做空间采样并扩大观测时间跨度以收集足够样本，影子元数据不随 FD 软上限线性膨胀（方法参考[空间采样与多候选模型研究](https://www.usenix.org/conference/atc17/technical-sessions/presentation/waldspurger)）。

决策每 64 个影响闲置复用的请求复核一次，样本不足时不依据该候选切换。收益需要覆盖切换差异和滞后门槛；收益相近且当前命中覆盖至少 90% 时，才允许主动缩容。全未命中无法区分一次扫描和超历史长度循环，不能单独作为缩容依据。原生资源硬压力可以立即降低上限，最低为 0。切换只改变保留集合，实际引用按后续请求逐步收敛。

统计键采用 `FileKey` 的带随机种子的 64 位指纹，不持有已退役的 Go `File` 对象；碰撞或对象地址再利用只会影响预测。实际身份仍按 `FileKey` 和 `descriptor_id` 严格区分，碰撞链不会合并 FD、权限或映射所有权。

### 批量退役与结束

| 事件 | 行为 |
|---|---|
| 闲置淘汰 | 同步回调只登记待退役 ID，不发 RPC、不关闭原生 FD |
| 下一次必要导入或换关联 | 在同一 `FilesUpdated` 中冻结并合并当前可退役资源 |
| 同 `source_fd` 权限升级 | 退役旧描述时不再把该 `source_fd` 放入 `removed`，保留同批 `upsert` 的新绑定 |
| 批次冻结前再次借出 | 取消该资源的待退役状态；冻结后由原锁保持批次不可变 |
| 待退役积累 | 达到 `min(64, max(1, 当前目标容量 / 8))`，或最老候选达到 100 ms，现有回收协程安排独立批次 |
| 资源压力 | 更新上限后先淘汰超额闲置资源，随后立即按同一批量路径确认退役，不等待数量或年龄门槛 |
| `Release` | 原 `unmap` 后只确认已经登记的待退役资源；闲置引用随空闲 stub 保留，仍受同一预算与资源压力约束。上游 stub 与 Sentry 共享 FD 表，复用 stub 时无需交付；hosted executor 是独立进程，保留闲置引用才能得到同样效果 |
| 断连 / 最终关闭 | 撤销原连接和执行端，按既有死亡确认顺序清空引用与索引 |

回收协程以 100 ms 定时复核年龄（100 ms 是开始安排的阈值，实际完成还受调度、原 `syscallThreadMu` 竞争和控制往返影响）。必要交付和退役确认继续与原 `mmap` 串行化，未知结果关闭原连接，不猜测接管状态。

映射只有这一条交付路径：没有逐 `mmap` 的单次 FD 交付、待用槽或逐映射 `fstat`，也不按 inode 合并实际 FD。DBT 的别名判断使用独立的底层内容身份，同一文件不同权限的引用之间仍保留代码失效关联。实现只在 hosted 接入与执行端里，gVisor 公共接口、decorfs 与 systrap ABI 不因此改变（[systrap 规则](../kernel/systrap.md#规则)）。
