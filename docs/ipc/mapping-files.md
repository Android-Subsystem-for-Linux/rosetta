# 映射文件与 FD 关联

[文档目录](../README.md) · [ExecutorControl](executor-control.md)

**直接利用上游 File/DataFD 和页引用约定；同步映射所需资源，不镜像整个宿主 FD 表。不修改 gVisor 树内，不新增提供者接口、替换计数或关闭通知。**

## 来源身份与已交付资源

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
| FileKey | Sentry 内的 `(memmap.File 对象, DataFD 数字)`(代码中的 `files.fileKey`)；持有 Go 对象引用防止对象身份被复用，**不保证源 FD 仍打开**，不跨进程传指针 |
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

当前 root/bind 的 appfs 装配没有启用 overlayfs_stale_read，沿上游的默认文件一致性假设，不改变挂载选项。该选项处理的是**宿主 overlayfs 只读旧句柄与新句柄内容可能不同**，与 guest 是否存在 overlay 挂载不同。

活连接不执行 checkpoint/restore 或替换 Kernel。未来若引入上述选项、原地换成无关文件的来源或新的设备映射语义，须单独 review 来源适配；当前方案不声称覆盖未接入的语义，也不自行添加 fallback。

## FilesUpdated 参数

Sentry → executor，沿用 `/com/github/rosetta/Executor` 的 `com.github.rosetta.ExecutorControl`。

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

### 容量与保留集合如何自适应

初始目标为64份闲置引用，真实上限来自 [ResourcePressureChanged](executor-control.md#resourcepressurechanged)。上限计算为 `max(0, 当前闲置数 + FD软上限 − 实际打开FD数 − fd_reserve)`；余量由执行端在通知中声明。快照包含活跃、待退役、ART 等进程内 FD，也包含资源表退役后仍被 Arc 持有的 FD；不能用资源表条目数代替实际占用。采样是余量提示，实际 dup/mmap 仍返回真实宿主错误。

| 状态 | 职责与边界 |
|---|---|
| 实际闲置索引 | 仍用现有 simplelru 保存全局闲置顺序；只有一份实际引用集合 |
| 精确保留模型 | 固定 LRU 与 LIRS 两种策略中的当前选择；保存统计指纹，不拥有 FD |
| 影子模型 | 以倍数容量展开至资源上限，保留仍合法的当前目标容量，比较近期预测命中；每个候选只保留最多256个采样驻留键和同规模非驻留历史 |
| 有界历史 | 保留最近8192个统计指纹，供容量变化或策略切换时初始化元数据；不预取 FD |
| 退役索引 | 非目标集合的闲置引用按最老优先淘汰；使用堆定位，避免每次淘汰扫描全体闲置资源 |

LRU 优先近期访问；LIRS（Low Inter-reference Recency Set）保留重复引用较稳定的来源，并用小队列接纳近期来源。两种策略及候选容量固定在 Table 内，不增加可插拔策略框架或产品依赖。大候选按统计指纹做空间采样，并扩大观测时间跨度以收集足够样本；影子元数据不会随 FD 软上限线性膨胀。链表节点在各模型内有界复用。缩小仿真的方法参考[空间采样与多候选模型研究](https://www.usenix.org/conference/atc17/technical-sessions/presentation/waldspurger)；产品参数与 FD 路径的效果以本项目实测为准。

决策每64个影响闲置复用的请求复核一次，样本不足时不依据该候选切换。收益需要覆盖切换差异和滞后门槛；收益相近且当前命中覆盖至少90%时，才允许主动缩容。全未命中无法区分一次扫描和超历史长度循环，不能单独作为缩容依据。原生资源硬压力可以立即降低上限，最低为0。切换只改变保留集合，实际引用按后续请求逐步收敛。

从闲置集借出只移除实际闲置索引，保留模型历史。仍有映射的来源直接走已确认关联，不更新影子模型。统计键采用 FileKey 的带随机种子的64位指纹，不持有已退役的 Go File 对象；碰撞或对象地址再利用只会影响预测。实际身份仍按 FileKey 和 descriptor_id 严格区分，碰撞链不会合并 FD、权限或映射所有权。

### 批量退役与结束

| 事件 | 行为 |
|---|---|
| 闲置淘汰 | 同步回调只登记待退役 ID，不发 RPC、不关闭原生 FD |
| 下一次必要导入或换关联 | 在同一 FilesUpdated 中冻结并合并当前可退役资源 |
| 同 source_fd 权限升级 | 退役旧描述时不再把该 source_fd 放入 removed，保留同批 upsert 的新绑定 |
| 批次冻结前再次借出 | 取消该资源的待退役状态；冻结后由原锁保持批次不可变 |
| 待退役积累 | 达到 `min(64, max(1, 当前目标容量/8))`，或最老候选达到100ms，现有回收协程安排独立批次 |
| 资源压力 | 更新上限后先淘汰超额闲置资源，随后按同一批量路径确认退役 |
| Release | 原 unmap 后只确认已经登记的待退役资源；闲置引用随空闲 stub 保留，仍受同一预算与资源压力约束。上游 stub 与 Sentry 共享 FD 表，复用 stub 的下一个 guest 映射相同来源时不需要任何交付；hosted executor 是独立进程，保留闲置引用才能得到同样效果 |
| 断连 / 最终关闭 | 撤销原连接和执行端，按既有死亡确认顺序清空引用与索引 |

回收协程以100ms定时复核年龄；100ms是开始安排的阈值，实际完成还受调度、原 syscallThreadMu 竞争和控制往返影响。执行端主动推送显著压力变化，接收端只合并最新快照并唤醒该协程；协程持原锁应用预算与退役，不进行定时资源查询。压力收缩产生的待退役批次立即安排，不等待数量或年龄门槛。必要交付和退役确认继续与原 mmap 串行化，未知结果关闭原连接，不猜测接管状态。

接收端只有在 retired 非空时才检查现有关联是否仍指向待退役资源。最后引用可能继续由映射或 DBT 读取者持有；表中退役并不等同于立即关闭 FD。

自适应目标是避免固定预算循环的全未命中退化并控制资源开销。较大候选的采样噪声和较长观测跨度可能使目标容量偏大；实际 FD 按需保留，不预留目标数量的 FD。有界预测、阶段切换和并发资源变化仍有成本，不承诺所有输入最优。

## 边界

映射只有这一条交付路径:没有逐 mmap 的单次 FD 交付、待用槽、逐映射 fstat,也不按 inode 合并实际 FD。DBT 的别名判断使用独立的底层内容身份,同一文件不同权限的引用之间仍保留代码失效关联。

实现只在 hosted 接入与执行端里；gVisor 公共接口、appfs 与 systrap ABI 不因此改变（[systrap 规则](../gvisor/systrap.md#规则)）。
