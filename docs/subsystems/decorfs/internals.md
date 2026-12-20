# decorfs 的存储布局、并发、Scrub 与原生 VFS 实现

[文档目录](../../README.md) · [decorfs 概览](overview.md) · [实测性能](../../results/filesystem.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/decorfs/` · `runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs/`

**decorfs 的全部共享状态位于 `<dataDir>/decorfs/`：一页永不替换的 `state` 页（`AFS2`）协调跨进程可见性与快速路径索引，`buckets/` 下 256 个持久桶目录各含一个 `m` 属性映射文件（`AFM2`）与 l2s 承载对象。设计取舍是最终一致性 + Scrub 修复：取消全局名称屏障锁与逐操作待办决定记录，常规文件创建、删除、改名、目录枚举与写入均零 `flock`；进程被杀留下的异常状态由打开时的 Quick Scrub 与定期/崩溃后的全量 `Scrub` 修复并压缩；Sentry VFS 在容器 rootfs / overlay 层启用 `Exclusive` 缓存，bind 挂载保留 `Shared` 重验证。**

```text
<dataDir>/decorfs/
  state                          4096 B，mmap（AFS2 v2），永不替换
  buckets/000..255/m             表头 1 页（无待办记录）+ 双副本槽数组 + xattr arena
  buckets/000..255/m.new         扩容/压缩时的临时文件，rename 原子替换
  buckets/000..255/dac           冷路径临时 DAC 撤销记录（仅 EACCES 补位期间存在）
  buckets/000..255/<object_id>   l2s 承载对象（原 inode）
```

---

## 存储布局

### 桶号与对象名

- 桶号是三位补零十进制数（`000`～`255`），由 `FNV-1a 64(LE64(host_dev) || LE64(host_ino)) % 256` 无随机种子计算。
- `object_id` 是首次 l2s 转换时生成的 128 位随机十六进制标识，固定不变。
- 初始化建齐 `buckets/000..255` 全部 256 个桶目录并永久保留（不删除重建），目录本身即桶 `flock` 载体。`dataDir` 规范化至真实路径，避免 `/data/user/0` 与 `/data/data` 分裂；宽泛 bind 按父目录 `dev/ino` 与名字隐藏 `decorfs/`，直接导出被拒绝。

### `state` 页（`AFS2` v2）

| 偏移 | 类型 | 内容 |
|---:|---|---|
| `0` / `4` | `u32` / `u32` | magic `AFS2` / version `2`（首次初始化先写 version，最后发布 magic） |
| `8` | `u64[4]` | `created`：标记该桶已有 `m`（未创建桶的查询在 1 ns 内直接返回空） |
| `40` | `u64[4]` | `dacPending`：标记该桶存在进行中的临时 DAC 补位记录 |
| `72` | `u32` | `capTotal`：全局携带 `security.capability` 的槽总数（为 0 时写入热路径直接跳过能力清除） |
| `76` / `80` | `u32` / `u32` | `l2sConverting` / `l2sConvertSeq`：首次 l2s 转换期间的非零标志与单调序号 |
| `84` | `u32` | `renameEpoch`：每次 `Rename` 前后各递增一次的单调纪元，供 `Scrub` 防止遍历期间并发改名导致误删 |
| `88` | `u64` | `lastScrub`：最近一次完整 `Scrub` 的 Unix 秒级时间戳 |
| `96` | `u16[256]` | `bucketCap`：各桶携带 `security.capability` 的槽数（两项打入 32 位字 CAS 更新） |
| `608` | `u32[256]` | `generation`：`m` 的换代计数 |
| `1632` | `u32[256]` | `lease`：跨进程 seqcount 租约序号，写者持桶 EX 期间为奇数 |
| `2656` | `u32[256]` | `attrEpoch`：各桶单调属性/链接/xattr 变更纪元，供 `Exclusive` 缓存做 O(1) 跨挂载新鲜度检查 |

### `m` 文件、双副本槽与 xattr blob（`AFM2` v2）

| 区间 | 内容 |
|---|---|
| `[0, 4096)` | 表头：magic `AFM2`、version `2`、capacity、used、arena 高水位、waste |
| `[4096, 4096 + capacity × 128)` | 槽数组，按 `(dev, ino)` 开放寻址，墓碑保留探测链；**无槽即无覆盖**，默认 owner 文件完全不建槽 |
| `[4096 + capacity × 128, arena)` | arena：仅存放 guest xattr 值（不再写入决策日志或路径字符串） |

每个槽 128 B，由两份 64 B 副本交替写入（偏移 `0`: `u64 gen`、`8/16`: `dev`/`ino`、`24/28`: `uid`/`gid`、`32`: `links`、`36`: `flags`（`UID`/`GID`/`Cap`/`Xattr`/`Tomb`）、`38`: `u16 crc`、`40/44`: xattr blob 偏移与长度、`48`: `object[16]`）。写入落到非权威副本：先置 `gen` 为奇数 → 写载荷与 CRC32C → 再置 `gen` 为偶数，防止 `SIGKILL` 撕裂表内已有槽。

#### xattr blob

格式为 `u32 count` 后接重复 `{u16 nameLen, u32 valueLen, name, value}`，单值上限 `XATTR_SIZE_MAX`。替换时追加新 blob，旧空间计入 `waste` 待扩容或 `Scrub` 压缩回收。槽内 `metaFlagXattr` 与 `metaFlagCap` 标志使 `Stat` 与 `DropCapability` 无需解码 blob 即可判断是否存在 xattr 或文件能力。

### 扩容、压缩与持久化边界

槽占用超过 3/4 或 arena 不足时，写者在桶 EX 内构建 `m.new`（拷贝存活槽与 xattr）→ `fsync` → 推进 `state.generation[桶]` → `rename` 原子替换 `m`。`Scrub` 在墓碑过多、waste 超过阈值或表容量显著大于存活槽时调用 `compact()` 收缩回紧凑容量。

- 属性写入依赖 `MAP_SHARED` 写回；guest `fsync` 同步真实 FD，再持桶 SH 映射当前代并 `msync`；`fdatasync` 只同步真实 FD；实例关闭只同步本进程写过的桶。
- `state` 与 `m` 格式不做向后兼容与数据迁移，升级采用卸载重装。

---

## 并发协调

同一 `dataDir` 下的所有 Sentry 与 Engine 共享一份 `decorfs/`，取消全局名称屏障锁后仅保留按需的桶锁与罕见首次 l2s 转换锁。

```mermaid
flowchart TB
    subgraph LockOrder["全局单向锁序（无全局名称屏障）"]
        L2S["1. 仅首次 l2s 转换：l2sMu + state 文件 flock"] --> K["2. 参与桶锁（000..255 升序）<br/>进程内 gate RWMutex + 桶目录 flock"]
    end
    subgraph SeqRead["读者无锁观察（seqcount）"]
        R1["读参与桶 state.lease"] --> Check1{"全偶？"}
        Check1 -->|否| FallSH["按桶序取 SH 重读并补偶"]
        Check1 -->|是| Read["读槽 + statx（校验 generation）"]
        Read --> Check2{"读屏障后 lease 未变？"}
        Check2 -->|是| Done["直接采用结果（零 flock）"]
        Check2 -->|否| FallSH
    end
```

### 协调原语与快路径

| 操作 | 常规热路径锁成本 | 说明 |
|---|---|---|
| 默认 `0:0` 文件/目录创建（无旧槽） | **零 `flock`** | 直接在目标名执行宿主 `openat`/`mkdirat`/`mknodat`/`symlinkat`，仅 umask 裁切时补 `chmod`，经 1 ns `created` 位图或无锁 `observe` 确认无旧槽即返回 |
| 非默认 owner 创建或复用旧槽 `ino` | 仅子桶 EX | 不锁父桶、不写临时暂存文件、不做二次 `renameat2` |
| `Rmdir` / 普通单链（`Nlink == 1`）非 l2s `Unlink` / `Rename` | **零 `flock`** | `Rmdir` 与 `RENAME_EXCHANGE` 直调宿主 syscall；非托管软链接且 `Nlink == 1` 时直接执行（`Rename` 前后各递增一次 `renameEpoch`），与罕见首次 l2s 转换通过 `l2sConverting`/`l2sConvertSeq` 无锁协调 |
| 原生硬链接（`Nlink > 1`）非 l2s `Unlink` / `Rename` | 参与桶按升序 EX | 锁内重做 `statx` 核验后执行删除或覆盖并递增 `attrEpoch`（`Rename` 同步递增 `renameEpoch`） |
| 目录枚举 `ReadDir` | **零 `flock`、普通项零 `statx`** | 直接消费 `getdents64` 返回的 `d_ino` 与 `d_type`，仅遇到 `DT_LNK` 时栈缓冲 `readlinkat` 判断是否为托管 l2s 别名 |
| 普通写入 `DropCapability` | **零 `flock`、零观察** | `capTotal == 0 || bucketCap[b] == 0` 时一次原子读直接返回 |
| `chown` / `setxattr` / `chmod` / 临时 DAC | 仅目标 inode 桶 EX | 变更完成后递增 `attrEpoch[b]`，通知跨挂载缓存 |
| 已有 l2s 对象的加名/删名/覆盖改名 | 参与桶按升序 EX | 维护 `links` 计数并在归零时删除 `<桶>/<object_id>` |
| 首次 l2s 转换（原生 `linkat` 被拒） | `state` EX → 参与桶升序 EX | 仅在 Android 禁用原生硬链接的首次转换时触发，移动原 inode 至 `<桶>/<object_id>` 并建立双边软链接 |

---

## 最终一致性与 Scrub 修复

**decorfs 不在实时热路径维护跨宿主目录与属性表的事务日志，而是采用类似 btrfs/ZFS 的两级 Scrub 机制确保任意 `SIGKILL` 或异常断电均可恢复并持续回收空间。**

```mermaid
flowchart TB
    Open["OpenHost(dataDir)"] --> Quick["Quick Scrub（微秒级、不阻塞活进程）<br/>清残留 l2sConverting · 补偶死租约 · 删 m.new · 撤回 dac"]
    Engine["Engine 启动（零容器运行前）"] --> Check{"NeedsScrub(24h)<br/>崩溃恢复标记或超过 24 小时？"}
    Check -->|否| Skip["跳过全量扫描（零启动开销）"]
    Check -->|是| Full["Host.Scrub(dataDir)<br/>遍历目录树 → 删孤儿 l2s 对象 · 校准 links · 剪枝死槽 · 重算能力计数 · 压缩桶表"]
```

| 阶段 | 触发时机 | 修复与维护内容 |
|---|---|---|
| **Quick Scrub** | 每次 `OpenHost` 自动执行 | 全部使用非阻塞 `LOCK_EX \| LOCK_NB` 探测，绝不干扰存活写者：清理死转换者遗留的 `l2sConverting`；补偶奇数 `lease` 并删除对应桶残留的 `m.new`；按 `state.dacPending` 位图恢复 `<桶>/dac` 记录的临时权限 |
| **全量 `Host.Scrub(roots...)`** | 引擎启动前若 `NeedsScrub(24h)` 为真（上次发生过崩溃恢复或距上次 Scrub 超过 24 小时），或显式调用 | 1. 扫描前记录 `beforeRename = state.renameEpoch` 与 256 个桶的 `beforeAttr[b]`；<br/>2. 遍历 `roots`（跳过 `decorfs/`），收集全部存活 `fileID` 及每个 l2s 承载对象的真实软链接引用数；<br/>3. 按桶取 EX：仅当 `renameEpoch == beforeRename && attrEpoch[b] == beforeAttr[b]`（遍历期间无并发改名且该桶无元数据写入），才安全删除孤儿 `buckets/<桶>/<object_id>`、校准 `links` 计数、剪枝死槽；<br/>4. 校验并重算全局 `capTotal` 与每桶 `bucketCap`（`renameEpoch` 未变时推进 `lastScrub` 并清除崩溃标记）；<br/>5. 对墓碑过多、arena `waste` 偏高或过度稀疏的桶执行 `compact()` 压缩 |

在线保护机制：遍历前记录全局 `beforeRename` 与每桶 `beforeAttr[b]`；所有改名都会递增 `renameEpoch`，新槽创建、l2s 转换与链接变更都会递增 `attrEpoch[b]`。即使在有并发写入或改名时调用 `Scrub`，受影响的桶也会自动跳过当轮破坏性剪枝与孤儿删除，只做安全的租约/能力重算与压缩。

---

## 原生 VFS 实现与 Exclusive 缓存

**decorfs 只有一条文件实现路径：Sentry VFS 直接调用宿主 FD 操作，并按挂载属性在 `Exclusive`（容器独占）与 `Shared`（跨进程共享）两种缓存语义间切换。**

### 挂载缓存策略

| 挂载来源 | 缓存模式 | dentry 缓存上限 | 缓存内容与新鲜度保障 |
|---|---|---|---|
| OCI 单目录 rootfs | `Exclusive` | 2048 正 dentry（只读 rootfs 为 1000）+ 每目录 1024 负 dentry | 跳过 `revalidatePath`/`revalidateOne`；缓存正/负 dentry、inode 元数据、`dirents`/`childrenSet` 与完整 xattr（含 `hasXattrs == false` 空态）；每次访问前通过 1 ns `inode.attrEpoch != state.attrEpoch[b]` 检查跨挂载/跨容器修改，失配时自动回源刷新；`AT_STATX_FORCE_SYNC` 强制回源 |
| Overlay 可写上层 | `Exclusive` | 2048 正 dentry + 每目录 1024 负 dentry | 同上，本地 `Create`/`Mkdir`/`Unlink`/`Rename`/`SetXattr`/`Write` 同步维护内存元数据、目录快照与负缓存 |
| Overlay 只读下层 | `Exclusive` | 1000 正 dentry + 每目录 1024 负 dentry | 与上层 overlay 的 4096 合并缓存配合，避免多层叠加耗尽 `RLIMIT_NOFILE = 32768`；overlay 每次目录查找查询 `trusted.overlay.opaque` 直接命中内存空 xattr 缓存，零宿主调用 |
| OCI bind 挂载 | `Shared` | 1000 正 dentry（不缓存负 dentry / dirents / xattr） | 保持逐级 `revalidatePath` 与实时宿主属性读取，确保与宿主或其他容器共享目录即时可见；本地写入同时递增 `attrEpoch` 使别名 `Exclusive` 挂载即时感知 |

### 数据句柄与映射边界

普通文件读写保持直接宿主 `preadv2`/`pwritev2` 与零拷贝 `mmapFD` 映射，不在 `MemoryFile` 双重缓冲常规读写，以避免 `mmap`/读写一致性分裂及 Android PSS 内存翻倍（LMK 风险）。`O_APPEND` 在 `Exclusive` 模式下 `attrEpoch` 未变时直接复用内存 `inode.size`，免去每次追加的 `statx`。

### 宿主侧调用方

中立宿主存储与元数据引擎位于 **`framework/decorfs/`**（零 `gvisor.dev/*` 与 `stateify` 依赖，仅依赖 Go 标准库与 `golang.org/x/sys/unix`，并在 `framework/decorfs/internal/statx` 内化 Android API 29 `statx`/`fstatat` 兼容回退），由 `runtime/engine/go`（镜像解层、层差异计算、快照/卷清理）与 `runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs`（薄 gVisor VFS 适配层）共同复用同一套 `Host`/`HostFile` API：

| 入口 | 作用 |
|---|---|
| `OpenHost(dataDir)` | 打开 `<dataDir>/decorfs/` 并运行非阻塞 Quick Scrub；用完 `Close` |
| `Host.NeedsScrub(interval)` / `Host.Scrub(roots...)` | 检查崩溃标记或周期并执行全量扫描修复与压缩，返回 `ScrubReport` |
| `Host.Resolve(path, readonly)` | 直接打开并固定绝对路径上的 inode（遇到 `EACCES`/`EPERM` 才按路径补祖先 search 位）；拒绝 `decorfs/` 内部路径 |
| `Lookup` / `ReadDir` / `Stat` / `Readlink` / `Open` | guest 视角的查找、无 `statx` 目录枚举、stat、链接目标和数据 FD |
| `Create` / `Mkdir` / `Mknod` / `Symlink` | 单步原生创建；仅非默认 owner 或 `ino` 存在旧槽时取子桶 EX 写槽 |
| `Link` / `Unlink` / `Rename` / `RemoveAll` | 名字变更；宿主拒绝硬链接时走 l2s；`RemoveAll` 逐项释放 l2s 计数与承载对象 |
| `SetStat` / `Chmod` / `SetXattr` / `GetXattr` / `ListXattr` / `RemoveXattr` | mode、时间、owner 与 guest xattr |

### 源码位置

- **中立宿主存储与元数据引擎（`framework/decorfs/`，零 gVisor 依赖）**：

| 文件 | 职责 |
|---|---|
| `store.go` / `metadata_{mapping,table}.go` / `state_page.go` / `scrub.go` | `AFS2` 状态页、`AFM2` 双副本桶表与压缩、Quick Scrub 与全量 `Scrub` |
| `host_{create,file,locks,lookup,metadata,name,socket,state,sync}.go` / `links.go` / `dirent.go` / `fence*.{go,s}` | `Host`/`HostFile`、256 桶锁、无锁观察与读屏障、单步创建、快路径删除/改名/无 `unsafe` 目录枚举、宿主 UDS 绑定与连接、DAC 适配与 l2s |
| `internal/statx/` | 内化的 Android API 29 `statx`/`fstatat` 兼容回退（`statx.go`、`statx_android_{cgo,nocgo}.go`、`statx_linux.go`） |

- **薄 gVisor VFS 适配层（`runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs/`）**：

| 文件 | 职责 |
|---|---|
| `mount.go` / `vfs_fs.go` | 挂载选项（`Exclusive`/`ReadOnly`）、Kernel 共享实例与 VFS 生命周期 |
| `dentry.go` / `inode*.go` / `host_inode.go` | 名称与 inode 身份、元数据与 `attrEpoch` 新鲜度、数据句柄与映射（直接持有 `*decorfs.Host` / `*decorfs.HostFile`） |
| `vfs_*.go` / `xattr_vfs.go` / `revalidate.go` | 路径解析、正/负 dentry 缓存、xattr 缓存、Shared 重验证与名字变更 |
| `regular_*.go` / `handle.go` / `directory.go` / `special_file.go` / `host_named_pipe.go` | 普通数据 I/O、共享数据句柄、目录快照缓存、宿主流与命名管道非阻塞打开/`POLLHUP` 感知 |
| `save_restore.go` / `restore_deleted.go` | checkpoint 的保存（自动剥离负 dentry）与恢复 |

支持范围和限制见[使用与能力](overview.md)，实测对比见[宿主文件系统性能](../../results/filesystem.md)。
