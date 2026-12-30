# decorfs 的存储布局、并发、Scrub 与原生 VFS 实现

[文档目录](../../README.md) · [decorfs 概览与语义](overview.md) · [实测性能](../../results/filesystem.md) · [存储布局](../../architecture/storage-layout.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/decorfs/` · `runtime/sentry/go/pkg/sentry/fsimpl/decorfs/`

多个 Sentry 和 Engine 进程会并发读写同一个数据目录，同时随时可能被系统 `SIGKILL` 强杀。为避免一把全局大锁把并发卡死，**`decorfs` 把全部共享持久化状态集中在 `<dataDir>/decorfs/` 下：用一页永不替换的共享内存映射页 `state`（`AFS2` 格式）协调跨进程可见性与快路径索引，再把元数据拆到 256 个分桶目录 `buckets/000..255/` 中，每个桶各自维护开放寻址属性表 `m`（`AFM2` 格式）与 `l2s`（软链接模拟硬链接）承载对象。** 整套存储靠「无全局锁 + `seqcount` 无锁读观察 + 两级自检修复（Scrub）」实现高并发下的最终一致性，常规的创建、删除、改名、列目录与写入热路径均不需要加 `flock` 文件锁。

```text
<dataDir>/decorfs/
  state                          4096 B，mmap（AFS2 v2），永不替换
  l2s.intent                     l2s 首转崩溃恢复意图（magic + CRC32C，双 fsync）
  buckets/000..255/m             表头 1 页 + 双副本 128 B 槽数组 + xattr arena（AFM2 v3）
  buckets/000..255/m.new         扩容或压缩临时文件，fsync + rename 原子替换
  buckets/000..255/dac           冷路径临时 DAC 补位撤销记录
  buckets/000..255/{object_id}   l2s 承载对象（原宿主 inode，128 位十六进制 ID）
```

---

## 存储布局

每个宿主文件按 `FNV-1a 64(LE64(host_dev) || LE64(host_ino)) % 256` 计算所属桶号（`000..255`）。初始化时会一次性建齐 256 个持久桶目录，直接拿桶目录本身作为桶级 `flock` 锁载体。`dataDir` 会先规范化到真实路径，避免 `/data/user/0` 与 `/data/data` 两条别名路径各写一份状态；宽泛 bind 挂载按父目录 `dev/ino` 和目录名自动隐藏 `decorfs/`，直接导出该目录会被拒绝。磁盘格式不做向后兼容与数据迁移，升级统一采用卸载重装。

### `state` 页（`AFS2` v2）

`state` 文件固定为 4096 B，以 `MAP_SHARED` 映射到各个进程且永不替换，保证所有进程看到的原子计数器和租约都落在同一物理页上：

| 偏移 | 类型 | 字段与作用 |
|---:|---|---|
| `0` / `4` | `u32` / `u32` | 魔数 `AFS2` / 版本号 `2`（初始化时先写 version，最后发布 magic 作为就绪标志） |
| `8` | `u64[4]` | `created`：位图，标记哪些桶已经建出 `m` 文件（查未建桶时 1 ns 就能直接返回空） |
| `40` | `u64[4]` | `dacPending`：位图，标记哪些桶存在进行中的 `<桶>/dac` 临时权限补位 |
| `72` | `u32` | `capTotal`：全局携带 `security.capability` 的槽总数（为 `0` 时写入热路径 1 ns 跳过能力清除） |
| `76` / `80` | `u32` / `u32` | `l2sConverting` / `l2sConvertSeq`：首次 `l2s` 转换标志与单调递增序号 |
| `84` / `88` | `u32` / `u64` | `renameEpoch`（每次 `Rename` 前后各递增一次，帮 Scrub 防止误删） / `lastScrub`（Unix 秒级时间戳） |
| `96` | `u16[256]` | `bucketCap`：各桶携带 `security.capability` 的槽数（每两项合进一个 32 位字做 CAS） |
| `608` | `u32[256]` | `generation`：各桶 `m` 文件的换代计数（扩容或压缩替换后递增） |
| `1632` | `u32[256]` | `lease`：跨进程 `seqcount` 租约序号（写者持有桶排他锁期间为奇数） |
| `2656` | `u32[256]` | `attrEpoch`：各桶单调属性 / 链接 / xattr 变更纪元，供 `Exclusive` 缓存做 O(1) 新鲜度检查 |

### `m` 文件、双副本槽与 xattr blob（`AFM2` v3）

为了既支持无锁快读、又防止写到一半遇到 `SIGKILL` 把记录写坏，每个桶的属性表 `m` 采用开放寻址哈希表加 128 B 双副本槽设计：

- **文件分区**：`[0, 4096)` 是表头（保存魔数 `AFM2`、version `3`、capacity、used、arena 高水位与 `waste`）；`[4096, 4096 + capacity x 128)` 是按 `(dev, ino)` 开放寻址的槽数组；其后是专门存放 guest xattr 的 arena 区。槽数组遵循**无槽即无覆盖**原则——默认 `0:0` 属主不会建槽，删除槽时会留下墓碑以免断开探测链。
- **抗撕裂双副本槽（128 B = 2 × 64 B）**：每个槽存两份 64 B 副本，写者永远交替写“非当前权威”的那一份。写入时先将 `gen` 置为奇数，写完载荷与覆盖连续区间 `src[8:64]` 的 32 位 CRC32C 校验和后，再把 `gen` 置为偶数提交，从而避免 `SIGKILL` 撕裂已有数据。读端由 `selectSlotCopy` 用有符号模差 `int32(g1 - g0) > 0` 选出最新副本，且 `nextSlotGen` 在回绕时跳过 `0`，免疫 `uint32` 溢出引发的 ABA 误判。每份 64 B 副本严守单个 64 B 缓存行与 8 字节对齐，字段依次为：`gen (u32)`、`crc32c (u32)`、`dev/ino (u64/u64)`、`uid/gid (u32/u32)`、`links (u32)`、`flags (u16)`（`UID`/`GID`/`Cap`/`Xattr`/`Tomb`）、`reserved (u16)`、`blobOff/blobLen (u32/u32)`、`object (byte[16])`。
- **扩容、压缩与落盘**：槽数组占用超过 3/4 或 xattr arena 空间不足时，写者在持有桶排他锁（EX）期间先写出 `m.new` → `fsync` → 递增 `state.generation[b]` → `rename` 原子替换 `m`。当墓碑或废弃空间（`waste`）过多，或者表过于稀疏时，Scrub 会调用 `compact()` 收缩。常规更新依赖 `MAP_SHARED` 由内核异步写回；guest 调用 `fsync` 时会同步真实文件 FD 和当前桶的 `msync`，实例关闭时只同步本进程写过的桶。

#### xattr blob

每个 xattr blob 的编码为 `u32 count`，后接重复的 `{u16 nameLen, u32 valueLen, name, value}`（单值上限为 `XATTR_SIZE_MAX`）。替换 xattr 时直接向 arena 尾部追加新 blob，并把旧空间计入 `waste`；槽内已带 `metaFlagXattr` 与 `metaFlagCap` 标志，因此 `Stat` 与 `DropCapability` 不用解码 blob 就能直接判断状态。

---

## 并发协调

同一个 `dataDir` 下的所有 Sentry 与 Engine 共享一份 `decorfs/`，但系统不设全局名称锁，而是靠**固定单向锁序**杜绝死锁，并结合 **`seqcount` 读者无锁观察**让高频操作绕开 `flock`（表中 `EX` 表示桶排他锁，`SH` 表示桶共享锁）：

```mermaid
flowchart TB
    subgraph LockOrder["全局单向锁序（避免死锁）"]
        L2S["1. 仅首次 l2s 转换：l2sMu + state 文件 flock"] --> K["2. 参与桶锁（按 000..255 升序）：gate RWMutex + 桶目录 flock"]
    end
    subgraph SeqRead["读者无锁观察（seqcount）"]
        R1["读参与桶 state.lease"] --> Check1{"全为偶数（无写者）？"}
        Check1 -->|"否"| FallSH["按桶序取共享锁 SH 重读并补偶"]
        Check1 -->|"是"| Read["读槽 + statx（校验 generation）"]
        Read --> Check2{"读屏障后 lease 未变？"}
        Check2 -->|"是"| Done["直接采用结果（零 flock）"]
        Check2 -->|"否"| FallSH
    end
```

| 操作 | 常规热路径锁成本 | 协调细节 |
|---|---|---|
| 默认 `0:0` 文件/目录创建（无旧槽） | **零 `flock`** | 直接对目标名调 `openat`/`mkdirat`/`mknodat`/`symlinkat`，只有在权限位被 `umask` 裁切时才补一次 `chmod`；通过 `created` 位图或无锁 `hasSlot` 确认没有旧槽即可返回 |
| 非默认 owner 创建或复用旧槽 `ino` | 仅子桶 EX | 不锁父桶，也不走写临时文件再 `renameat2` 的绕路流程 |
| `Rmdir` / 单链（`Nlink == 1`）非 `l2s` `Unlink` / `Rename` | **零 `flock`** | `Rmdir` 与 `RENAME_EXCHANGE` 直调宿主系统调用；单链非托管项直接执行（`Rename` 前后各递增一次 `renameEpoch`），并与罕见的首次 `l2s` 转换通过 `l2sConverting`/`l2sConvertSeq` 无锁协调 |
| 原生硬链接（`Nlink > 1`）或已有 `l2s` 名字变更 | 参与桶升序 EX | 加锁后重做 `statx` 确认现状再执行，维护 `links` 计数（归零时删除承载对象）并递增 `attrEpoch` 与 `renameEpoch` |
| 目录枚举 `ReadDir` | **零 `flock` · 普通项零 `statx`** | 直接消费 `getdents64` 返回的 `d_ino` 与 `d_type`，只有遇到符号链接 `DT_LNK` 时才用栈缓冲调 `readlinkat` 判断是否为托管 `l2s` 别名 |
| 普通写入 `DropCapability` | **零 `flock` · 零观察** | 只要 `capTotal == 0 || bucketCap[b] == 0`，一次原子读即可在纳秒级直接返回 |
| `chown` / `setxattr` / `chmod` / 临时 DAC | 仅目标桶 EX | 临时 DAC 补位在同一次桶 EX 内写出 `<桶>/dac` 并置位 `state.dacPending`，读者因 `lease` 变化自动转取 SH，绝不会看到临时权限位；操作完成后递增 `attrEpoch[b]` |
| 首次 `l2s` 转换（原生 `linkat` 被拒） | `state` EX → 参与桶升序 EX | 在 `Renameat2` 前先持久化写入带魔数与 CRC32C 的 `decorfs/l2s.intent`（文件与目录双 `fsync`），把原 inode 移至 `buckets/{b}/{object_id}` 并建好双边软链接后，再删除 intent 并 `fsync` 目录（仅冷路径触发，常规热路径零开销） |

---

## 最终一致性与 Scrub 修复

为了换取热路径零锁高吞吐，`decorfs` 不维护跨操作的崩溃事务日志。如果进程在修改元数据、临时补权限或首次 `l2s` 转换中途被强杀，就由两级自检修复机制（**Quick Scrub** 与**全量 `Host.Scrub`**）兜底清理：

```mermaid
flowchart TB
    Open["OpenHost(dataDir)"] --> Quick["Quick Scrub（微秒级 · 非阻塞 LOCK_NB）：清 l2sConverting · 补偶死租约 · 删 m.new · 撤回 dac"]
    Engine["Engine 启动（零容器运行前）"] --> Check{"NeedsScrub(24h)：有崩溃标记或距上次超 24 小时？"}
    Check -->|"否"| Skip["跳过全量扫描（零启动开销）"]
    Check -->|"是"| Full["Host.Scrub：遍历目录树 -> 删孤儿 l2s · 校准 links · 剪枝死槽 · 重算能力计数 · 压缩桶表"]
```

- **Quick Scrub**（每次 `OpenHost` 自动运行）：只用非阻塞锁 `LOCK_EX | LOCK_NB` 探测，绝不卡住正在运行的活跃写者。它会清理残留的 `l2sConverting`，恢复未完成的 `decorfs/l2s.intent`，把死写者留下的奇数租约补回偶数并删掉残缺的 `m.new`，再按 `state.dacPending` 撤回残留的 `<桶>/dac` 临时权限。其中恢复 `l2s.intent` 时会先检查 `bodyID` 是否已写入桶表：已入表说明首转已经提交，只删 intent 文件，绝不把文件迁回原位以免破坏硬链接；尚未入表且原名缺失时，才先恢复 `dacPending` 再把 `bodyPath` 迁回 `oldName`，并计入 `ScrubReport.RecoveredL2SIntents`。
- **全量 `Host.Scrub(roots...)`**（引擎启动前按 `NeedsScrub(24h)` 条件触发，也可显式调用）：
  1. 扫描前先阻塞恢复残留的 `l2s.intent`，再拍下全局 `beforeRename = state.renameEpoch` 与全部 256 个桶的 `beforeAttr[b]` 快照（若仍有未完成 intent，则禁止执行孤儿清理，防止误删承载对象）。
  2. 遍历 `roots`（跳过 `decorfs/`），收集所有存活的 `fileID` 以及每个 `l2s` 承载对象真实的软链接引用数。
  3. 逐桶取 EX：只有当 `renameEpoch == beforeRename && attrEpoch[b] == beforeAttr[b]`（说明扫描期间没有并发改名也没有该桶写入）时，才执行孤儿承载对象删除、校准 `links` 与剪枝死槽；期间发生并发改动的桶会自动跳过破坏性清理，只做安全的租约修复、能力计数重算与表压缩。
  4. 重算 `capTotal` 与 `bucketCap`；如果扫描期间 `renameEpoch` 没有变化，就更新 `lastScrub` 并清除崩溃标记，最后对墓碑或 `waste` 过高的桶调用 `compact()`。

---

## 原生 VFS 实现与 Exclusive 缓存

`decorfs` 只有一条直接操作宿主 FD 的实现路径。Sentry 里的薄 VFS 适配层按挂载来源在 `Exclusive` 与 `Shared` 两种缓存模式间切换：容器独享的 rootfs 与镜像层走 `Exclusive`，靠共享 `attrEpoch` 做 1 ns 新鲜度检查以大幅减少宿主系统调用；与宿主外部共享的 bind 挂载走 `Shared`，老实逐级重验证外部改动。

| 挂载来源 | 缓存模式 | dentry 缓存上限 | 缓存范围与新鲜度保障 |
|---|---|---|---|
| OCI 单目录 rootfs / Overlay 可写上层 | `Exclusive` | 2048 正 dentry（只读 1000）+ 每目录 1024 负 dentry | 跳过 `revalidatePath`，在内存中缓存正/负 dentry、元数据、`dirents`/`childrenSet` 与完整 xattr（包括“无 xattr”的空态）；访问时只需 1 ns 检查 `inode.attrEpoch == state.attrEpoch[b]`，不一致或显式带 `AT_STATX_FORCE_SYNC` 时才回源刷新 |
| Overlay 只读下层 | `Exclusive` | 1000 正 dentry + 每目录 1024 负 dentry | 配合上层 overlay 的 4096 合并缓存控制 FD 总占用（`RLIMIT_NOFILE = 32768`）；overlay 查找 `trusted.overlay.opaque` 直接命中内存空 xattr 缓存，零宿主调用 |
| OCI bind 挂载 | `Shared` | 1000 正 dentry（不缓存负 dentry / dirents / xattr） | 逐级执行 `revalidatePath`，实时感知宿主或其他容器的修改；本地写入时同步递增 `attrEpoch`，通知共享同一 inode 的 `Exclusive` 挂载及时刷新 |

- **零双重缓冲边界**：普通文件读写直接走宿主 `preadv2`/`pwritev2` 以及基于 `readFD` 的零拷贝映射，不在 gVisor 的 `MemoryFile` 里再缓存一份常规读写数据，从而避免缓存一致性分裂和内存（PSS）翻倍；在 `Exclusive` 模式下，只要 `attrEpoch` 未变化，`O_APPEND` 可以直接复用内存中的 `inode.size`。

### 宿主侧调用方

中立存储引擎 `framework/decorfs` 不依赖 gVisor 或 `stateify`（通过 `framework/foundation/go/{statx,dirent}` 复用 API 29 `statx` 兼容回退与零分配 `getdents64` 解码），由 `runtime/engine/go`（负责解镜像层、计算层差异、清理卷）和 `runtime/sentry/go/pkg/sentry/fsimpl/decorfs` 共用。两者使用同一套 `Host`/`HostFile` API，涵盖 `OpenHost`、`NeedsScrub`/`Scrub`、`Resolve`、`Lookup`/`ReadDir`/`Stat`/`Readlink`/`Open`、`Create`/`Mkdir`/`Mknod`/`Symlink`、`Link`/`Unlink`/`Rename`/`RemoveAll` 与 `SetStat`/`Chmod`/`*Xattr`。

| 组件层 | 代码位置 | 职责分组 |
|---|---|---|
| 中立元数据与持久化 | `framework/decorfs/`（`store` · `state_page` · `metadata_*` · `scrub`） | `AFS2` 状态页、`AFM2` 双副本桶表与压缩、Quick Scrub 与全量 `Scrub` |
| 宿主文件操作与兼容 | `framework/decorfs/`（`host_*` · `links` · `fence*`）· `framework/foundation/go/{statx,dirent}` | 256 桶锁、`seqcount` 屏障、单步创建、无 `statx` 枚举、宿主 UDS、DAC 适配、`l2s` 与 API 29 `statx` 回退 |
| Sentry VFS 适配层 | `runtime/sentry/go/pkg/sentry/fsimpl/decorfs/` | 挂载选项（`Exclusive`/`Shared`）、正/负 dentry 与 `attrEpoch` 新鲜度、直映数据 I/O、宿主 FIFO/UDS 与 checkpoint 保存/恢复（保存时自动剥离负 dentry） |
