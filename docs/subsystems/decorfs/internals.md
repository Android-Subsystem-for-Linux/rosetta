# decorfs 的存储布局、并发、Scrub 与原生 VFS 实现

[文档目录](../../README.md) · [decorfs 概览与语义](overview.md) · [实测性能](../../results/filesystem.md) · [存储布局](../../architecture/storage-layout.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/decorfs/` · `runtime/sentry/go/pkg/sentry/fsimpl/decorfs/`

**`decorfs` 的全部共享持久化状态集中在 `<dataDir>/decorfs/`：一页永不替换的 `state` 页（`AFS2`）协调跨进程可见性与快速路径索引，`buckets/000..255/` 各自存放开放寻址属性表 `m`（`AFM2`）与 l2s 承载对象。** 存储层以“无全局锁 + `seqcount` 读者观察 + 两级 Scrub”支撑高并发最终一致性，热路径常规创建、删除、改名、目录枚举与写入均零 `flock`。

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

桶号为 `FNV-1a 64(LE64(host_dev) || LE64(host_ino)) % 256`（`000..255`），初始化时建齐 256 个持久桶目录作为桶级 `flock` 载体。`dataDir` 规范化至真实路径以防 `/data/user/0` 与 `/data/data` 分裂；宽泛 bind 按父目录 `dev/ino` 与名字隐藏 `decorfs/`，直接导出被拒绝。格式不做向后兼容与数据迁移，升级采用卸载重装。

### `state` 页（`AFS2` v2）

| 偏移 | 类型 | 字段与作用 |
|---:|---|---|
| `0` / `4` | `u32` / `u32` | magic `AFS2` / version `2`（初始化先写 version，最后发布 magic） |
| `8` | `u64[4]` | `created`：标记已有 `m` 的桶（未建桶查询 1 ns 返回空） |
| `40` | `u64[4]` | `dacPending`：标记存在进行中 `<桶>/dac` 临时权限补位的桶 |
| `72` | `u32` | `capTotal`：全局携带 `security.capability` 的槽总数（为 0 时写入热路径 1 ns 跳过能力清除） |
| `76` / `80` | `u32` / `u32` | `l2sConverting` / `l2sConvertSeq`：首次 l2s 转换标志与单调序号 |
| `84` / `88` | `u32` / `u64` | `renameEpoch`（每次 `Rename` 前后各递增，供 Scrub 防误删）/ `lastScrub`（Unix 秒级时间戳） |
| `96` | `u16[256]` | `bucketCap`：各桶携带 `security.capability` 的槽数（两项合入 32 位字 CAS） |
| `608` | `u32[256]` | `generation`：`m` 换代计数 |
| `1632` | `u32[256]` | `lease`：跨进程 `seqcount` 租约序号（写者持桶 EX 期间为奇数） |
| `2656` | `u32[256]` | `attrEpoch`：各桶单调属性/链接/xattr 变更纪元，供 `Exclusive` 缓存做 O(1) 新鲜度核对 |

### `m` 文件、双副本槽与 xattr blob（`AFM2` v3）

- **文件分区**：`[0, 4096)` 为表头（`AFM2`、version 3、capacity、used、arena 高水位、waste）；`[4096, 4096 + capacity x 128)` 为按 `(dev, ino)` 开放寻址的槽数组（**无槽即无覆盖**，默认 owner 不建槽；墓碑保留探测链）；其后为仅存放 guest xattr 的 arena。
- **抗撕裂双副本槽（128 B = 2 x 64 B）**：写者交替写入非权威副本——先置 `gen` 为奇数、写载荷与完整 32-bit CRC32C（覆盖单段连续 `src[8:64]`）、再置 `gen` 为偶数，防止 `SIGKILL` 撕裂已有槽；`selectSlotCopy` 以有符号模差 `int32(g1 - g0) > 0` 选最新副本且 `nextSlotGen` 跳过 `0` 免疫 `uint32` 回绕 ABA。每份 64 B 副本布局为：`gen (u32)`、`crc32c (u32)`、`dev/ino (u64/u64)`、`uid/gid (u32/u32)`、`links (u32)`、`flags (u16)`（`UID`/`GID`/`Cap`/`Xattr`/`Tomb`）、`reserved (u16)`、`blobOff/blobLen (u32/u32)`、`object (byte[16])`（严守 64 B 单缓存行与 8 字节对齐）。
- **扩容、压缩与落盘**：占用超 3/4 或 arena 不足时，写者在桶 EX 内构建 `m.new` -> `fsync` -> 推进 `state.generation[b]` -> `rename` 原子替换 `m`；Scrub 在墓碑/waste 过高或过度稀疏时调用 `compact()` 收缩。常规写入依赖 `MAP_SHARED` 写回；guest `fsync` 同步真实 FD 与当前桶 `msync`，实例关闭只同步本进程写过的桶。

#### xattr blob

格式为 `u32 count` 后接重复 `{u16 nameLen, u32 valueLen, name, value}`（单值上限 `XATTR_SIZE_MAX`）。替换时追加新 blob 并把旧空间计入 `waste`；槽内 `metaFlagXattr` 与 `metaFlagCap` 标志使 `Stat` 与 `DropCapability` 无需解码 blob 即可判定状态。

---

## 并发协调

同一 `dataDir` 下所有 Sentry 与 Engine 共享一份 `decorfs/`，无全局名称屏障锁，仅按全局单向锁序按需取锁：

```mermaid
flowchart TB
    subgraph LockOrder["全局单向锁序"]
        L2S["1. 仅首次 l2s 转换：l2sMu + state 文件 flock"] --> K["2. 参与桶锁（000..255 升序）：gate RWMutex + 桶目录 flock"]
    end
    subgraph SeqRead["读者无锁观察（seqcount）"]
        R1["读参与桶 state.lease"] --> Check1{"全偶？"}
        Check1 -->|"否"| FallSH["按桶序取 SH 重读并补偶"]
        Check1 -->|"是"| Read["读槽 + statx（校验 generation）"]
        Read --> Check2{"读屏障后 lease 未变？"}
        Check2 -->|"是"| Done["直接采用结果（零 flock）"]
        Check2 -->|"否"| FallSH
    end
```

| 操作 | 常规热路径锁成本 | 协调细节 |
|---|---|---|
| 默认 `0:0` 文件/目录创建（无旧槽） | **零 `flock`** | 目标名直接 `openat`/`mkdirat`/`mknodat`/`symlinkat`，仅 umask 裁切时补 `chmod`，经 `created` 位图或无锁 `hasSlot` 观察确认无旧槽即返回 |
| 非默认 owner 创建或复用旧槽 `ino` | 仅子桶 EX | 不锁父桶、不写临时文件或二次 `renameat2` |
| `Rmdir` / 单链（`Nlink == 1`）非 l2s `Unlink` / `Rename` | **零 `flock`** | `Rmdir` 与 `RENAME_EXCHANGE` 直调宿主 syscall；单链非托管项直接执行（`Rename` 前后各递增 `renameEpoch`），与罕见首次 l2s 转换经 `l2sConverting`/`l2sConvertSeq` 无锁协调 |
| 原生硬链接（`Nlink > 1`）或已有 l2s 名字变更 | 参与桶升序 EX | 锁内重做 `statx` 核验后执行，维护 `links` 计数（归零删承载对象）并递增 `attrEpoch` / `renameEpoch` |
| 目录枚举 `ReadDir` | **零 `flock` · 普通项零 `statx`** | 直接消费 `getdents64` 的 `d_ino`/`d_type`，仅遇 `DT_LNK` 时栈缓冲 `readlinkat` 识别托管 l2s 别名 |
| 普通写入 `DropCapability` | **零 `flock` · 零观察** | `capTotal == 0 || bucketCap[b] == 0` 时一次原子读纳秒返回 |
| `chown` / `setxattr` / `chmod` / 临时 DAC | 仅目标桶 EX | 临时 DAC 在同一次桶 EX 内写 `<桶>/dac` 并置 `state.dacPending`，读者因 `lease` 变化转 SH 不会看到临时位；完成后递增 `attrEpoch[b]` |
| 首次 l2s 转换（原生 `linkat` 被拒） | `state` EX -> 参与桶升序 EX | `Renameat2` 前持久化写入带 magic + CRC32C 的 `decorfs/l2s.intent`（文件与目录双 `fsync`），将原 inode 移至 `buckets/{b}/{object_id}` 并建双边软链接后删除 intent 并 `fsync` 目录（仅冷路径，常规热路径零开销） |

---

## 最终一致性与 Scrub 修复

```mermaid
flowchart TB
    Open["OpenHost(dataDir)"] --> Quick["Quick Scrub（微秒级 · 非阻塞 LOCK_NB）：清 l2sConverting · 补偶死租约 · 删 m.new · 撤回 dac"]
    Engine["Engine 启动（零容器运行前）"] --> Check{"NeedsScrub(24h)：崩溃标记或超 24 小时？"}
    Check -->|"否"| Skip["跳过全量扫描（零启动开销）"]
    Check -->|"是"| Full["Host.Scrub：遍历树 -> 删孤儿 l2s · 校准 links · 剪枝死槽 · 重算能力计数 · 压缩桶表"]
```

- **Quick Scrub**（每次 `OpenHost` 自动运行）：以非阻塞 `LOCK_EX | LOCK_NB` 探测，绝不阻塞活写者，清理残留 `l2sConverting`、恢复未完成的 `decorfs/l2s.intent`（若 `bodyID` 已入表说明首转已提交则仅清 intent 绝不回迁破坏硬链接，否则在原名缺失时先恢复 `dacPending` 再回迁 `bodyPath -> oldName`，计入 `ScrubReport.RecoveredL2SIntents`）、补偶死租约并删残缺 `m.new`、按 `state.dacPending` 撤回 `<桶>/dac` 临时权限。
- **全量 `Host.Scrub(roots...)`**（引擎启动前按 `NeedsScrub(24h)` 触发或显式调用）：
  1. 扫描前先阻塞恢复残留 `l2s.intent`，并拍下全局 `beforeRename = state.renameEpoch` 与全部 256 桶 `beforeAttr[b]` 快照（存在未完成 intent 时拦截孤儿清理，杜绝误删承载对象）。
  2. 遍历 `roots`（跳过 `decorfs/`）收集存活 `fileID` 与各 l2s 承载对象的真实软链接引用数。
  3. 逐桶取 EX：仅当 `renameEpoch == beforeRename && attrEpoch[b] == beforeAttr[b]`（期间无并发改名或桶写入）才删除孤儿承载对象、校准 `links` 与剪枝死槽；并发受影响桶自动跳过破坏性清理，仅做安全的租约/能力重算与压缩。
  4. 重算 `capTotal`/`bucketCap`，若 `renameEpoch` 未变则更新 `lastScrub` 并清除崩溃标记，对高墓碑/高 waste 桶调用 `compact()`。

---

## 原生 VFS 实现与 Exclusive 缓存

`decorfs` 只有一条直接宿主 FD 实现路径，由 Sentry 薄 VFS 适配层按挂载来源在 `Exclusive` 与 `Shared` 间切换缓存策略：

| 挂载来源 | 缓存模式 | dentry 缓存上限 | 缓存范围与新鲜度保障 |
|---|---|---|---|
| OCI 单目录 rootfs / Overlay 可写上层 | `Exclusive` | 2048 正 dentry（只读 1000）+ 每目录 1024 负 dentry | 跳过 `revalidatePath`，缓存正/负 dentry、元数据、`dirents`/`childrenSet` 与完整 xattr（含空态）；访问时 1 ns 核对 `inode.attrEpoch == state.attrEpoch[b]`，失配或 `AT_STATX_FORCE_SYNC` 回源刷新 |
| Overlay 只读下层 | `Exclusive` | 1000 正 dentry + 每目录 1024 负 dentry | 配合上层 overlay 4096 合并缓存控制 FD 占用（`RLIMIT_NOFILE = 32768`）；overlay 查找 `trusted.overlay.opaque` 直接命中内存空 xattr 缓存，零宿主调用 |
| OCI bind 挂载 | `Shared` | 1000 正 dentry（不缓存负 dentry / dirents / xattr） | 逐级 `revalidatePath` 实时感知宿主或他容器变更；本地写入同步递增 `attrEpoch` 通知同 inode 的 `Exclusive` 挂载 |

- **零双重缓冲边界**：普通文件读写直走宿主 `preadv2`/`pwritev2` 与基于 `readFD` 的零拷贝映射，不在 `MemoryFile` 双重缓冲常规读写，避免一致性分裂与 PSS 翻倍；`Exclusive` 模式下 `attrEpoch` 未变时 `O_APPEND` 直接复用内存 `inode.size`。

### 宿主侧调用方

中立存储引擎 `framework/decorfs` 零 gVisor/`stateify` 依赖（内化 `internal/statx` API 29 回退），由 `runtime/engine/go`（解层、层差异、卷清理）与 `runtime/sentry/go/pkg/sentry/fsimpl/decorfs` 共用 `Host`/`HostFile` API：`OpenHost`、`NeedsScrub`/`Scrub`、`Resolve`、`Lookup`/`ReadDir`/`Stat`/`Readlink`/`Open`、`Create`/`Mkdir`/`Mknod`/`Symlink`、`Link`/`Unlink`/`Rename`/`RemoveAll`、`SetStat`/`Chmod`/`*Xattr`。

| 组件层 | 代码位置 | 职责分组 |
|---|---|---|
| 中立元数据与持久化 | `framework/decorfs/`（`store` · `state_page` · `metadata_*` · `scrub`） | `AFS2` 状态页、`AFM2` 双副本桶表与压缩、Quick Scrub 与全量 `Scrub` |
| 宿主文件操作与兼容 | `framework/decorfs/`（`host_*` · `links` · `dirent` · `fence*` · `internal/statx/`） | 256 桶锁、`seqcount` 屏障、单步创建、无 `statx` 枚举、宿主 UDS、DAC 适配、l2s 与 API 29 `statx` 回退 |
| Sentry VFS 适配层 | `runtime/sentry/go/pkg/sentry/fsimpl/decorfs/` | 挂载选项（`Exclusive`/`Shared`）、正/负 dentry 与 `attrEpoch` 新鲜度、直映数据 I/O、宿主 FIFO/UDS 与 checkpoint 保存/恢复（保存自动剥离负 dentry） |
