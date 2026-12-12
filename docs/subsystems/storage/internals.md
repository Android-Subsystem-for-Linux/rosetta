# decorfs 的存储布局、并发恢复与原生 VFS 实现

[文档目录](../../README.md) · [decorfs 概览](overview.md) · [实测性能](../../results/filesystem.md) · [术语表](../../guide/glossary.md)

**decorfs 的全部共享状态位于 `<dataDir>/filesystem/`：一页永不替换的 `state` 页协调跨进程可见性，256 个持久桶目录各含一个 `m` 属性映射文件（与 l2s 承载对象），写者用目录 `flock` 互斥，读者无锁比较租约序号，多步操作先写决定记录以支持进程崩溃后的幂等恢复；Sentry VFS 在其上直接调用宿主 FD 操作，无独立 Gofer 进程或 LISAFS 通道。**

```
<dataDir>/filesystem/
  state                  4096 B，mmap，永不替换
  000..255/m             表头 1 页（含 8 条待办记录）+ 槽数组 + arena
  000..255/m.new         重写时的临时文件，下次重写复用
  000..255/<object_id>   l2s 承载对象（原 inode）
```

---

## 存储布局

### 桶号与对象名

- 桶号是三位补零十进制数（`000`～`255`），由 `FNV-1a 64(LE64(host_dev) || LE64(host_ino)) % 256` 无随机种子计算。
- `object_id` 是首次 l2s 转换时生成的 128 位随机十六进制标识，固定不变。
- 初始化建齐全部 256 个桶目录并永久保留（不删除重建），目录本身即桶 `flock` 载体。`dataDir` 规范化至真实路径，避免 `/data/user/0` 与 `/data/data` 分裂；宽泛 bind 按父目录 `dev/ino` 与名字隐藏 `filesystem/`，直接导出被拒绝。

### `state` 页

| 偏移 | 类型 | 内容 |
|---:|---|---|
| `0` / `4` | `u32` / `u32` | magic `AFS1` / version（首次初始化先写 version，最后发布 magic） |
| `8` | `u64[4]` | `created`：标记该桶已有 `m` |
| `72` | `u16[256]` | `pending`：该桶待办记录数（两项打入 32 位字 CAS 更新） |
| `584` | `u32[256]` | `generation`：`m` 的换代计数 |
| `1608` | `u32[256]` | `lease`：跨进程 seqcount 租约序号，写者持桶 EX 期间为奇数 |

### `m` 文件、双副本槽与 xattr blob

| 区间 | 内容 |
|---|---|
| `[0, 4096)` | 表头：magic、version、capacity、used、arena 高水位、waste、`records[8]`（偏移 64 起，每条 160 B） |
| `[4096, 4096 + capacity × 128)` | 槽数组，按 `(dev, ino)` 开放寻址，墓碑保留探测链；**无槽即无覆盖**，常见默认 owner 文件完全不碰表 |
| `[4096 + capacity × 128, arena)` | arena：guest xattr 值、待办记录中的路径与名字 |

每个槽 128 B，由两份 64 B 副本交替写入（偏移 `0`: `u64 gen`、`8/16`: `dev`/`ino`、`24/28`: `uid`/`gid`、`32`: `links`、`36`: `flags`、`38`: `u16 crc`、`40/44`: xattr blob 偏移与长度、`48`: `object[16]`）。写入落到非权威副本：先置 `gen` 为奇数 → 写载荷与 CRC → 再置 `gen` 为偶数，确保中途被杀时另一份仍为完整旧值。

#### xattr blob

格式为 `u32 count` 后接重复 `{u16 nameLen, u32 valueLen, name, value}`，单值上限 `XATTR_SIZE_MAX`。替换时追加新 blob，旧空间计入 `waste` 待扩容/换代回收。

#### 待办记录

表头 `records[8]` 每条 160 B，记录 kind、mode、base 计数、随机 id、参与者 inode、承载对象 id 及指向 arena 的路径/名字。写入先落 body 再写 CRC；清除先写 `crc = 0`，中途被杀留下的无效记录不会令旧记录复活。

### 扩容换代与持久化边界

槽占用超过 3/4 或 arena 不足时，写者在桶 EX 内构建 `m.new`（拷贝存活槽、xattr 与待办记录）→ `fsync` → 推进 `state.generation[桶]` → `rename` 替换 `m` 并同步目录。

- 属性写入依赖 `MAP_SHARED` 写回，保证进程崩溃可恢复，不承诺掉电逐操作跨宿主目录原子落盘。
- guest `fsync` 同步真实 FD，再持桶 SH 映射当前代并 `msync`（同步前先撤回临时权限）；`fdatasync` 只同步真实 FD；实例关闭只同步本进程取得过 EX 的桶。`state` 与 `m` 格式仅同次构建内兼容，不做跨版本迁移。

---

## 并发协调

同一 `dataDir` 下的所有 Sentry 共享一份 `filesystem/`，协调按实际参与操作的真实 `dev/ino` 选桶（l2s 名字按承载对象原 `dev/ino` 选桶）。

```mermaid
flowchart TB
    subgraph LockOrder["全局单向锁序（禁止反向申请）"]
        B["1. 名称屏障<br/>filesystem/ 根目录 flock"] --> K["2. 参与桶锁（000..255 升序）<br/>进程内 gate RWMutex + 桶目录 flock"]
    end
    subgraph SeqRead["读者无锁观察（seqcount）"]
        R1["读参与桶 state.lease 与 pending"] --> Check1{"全偶且 pending == 0？"}
        Check1 -->|否| FallSH["按桶序取 SH 重读"]
        Check1 -->|是| Read["读槽 + statx（校验 generation）"]
        Read --> Check2{"读屏障后 lease 未变？"}
        Check2 -->|是| Done["直接采用结果（零 flock）"]
        Check2 -->|否| FallSH
        FallSH --> Pend{"发现 pending != 0？"}
        Pend -->|否| Done
        Pend -->|是| Rec["释放全部桶 → 取名称屏障 EX 恢复 → 重取桶"]
        Rec --> Done
    end
```

### 协调原语与加锁顺序

| 原语 | 载体 | 保护对象 | 持有者 |
|---|---|---|---|
| 名称屏障 | 私有根目录 FD 的 `flock` | 防止恢复、目录改名和挂载源解析与进行中写者交错 | 写者 SH；恢复、目录改名、挂载源解析 EX |
| 桶锁 | 桶目录 `000`～`255` FD 的 `flock` | 槽、待办记录、承载对象与名字变更 | 写者 EX；观察失败重读与 `fsync` SH |
| 租约序号 | `state.lease[桶]` | 让无锁读者检测并发写者 | 写者进出 EX 推进；观察前后比较 |

进程内每个桶另有一把读写锁复用本进程的内核 SH；`flock` 随进程退出/被杀自动由内核释放，单实例最多打开 257 个目录 FD。

| 操作 | 严格锁序 |
|---|---|
| 单 inode 写入（`chown`/`setxattr`/清 capability/临时权限） | 名称屏障 SH → 该桶 EX |
| 名字变更（`link`/`unlink`/`rename`/l2s） | 名称屏障 SH → 参与桶按桶号升序 EX |
| `create` | 全程名称屏障 SH；依次单独持父桶 EX → 子桶 EX → 父桶 EX |
| 只读观察 | 不取锁；失败后按参与桶升序取 SH |
| 恢复、目录改名、挂载源解析 | 名称屏障 EX → 逐条恢复待办记录（各取参与桶 EX）→ 本次涉及桶 |

全局锁图唯一方向：**名称屏障先于桶，多桶按桶号升序**。持有桶时绝不反向申请名称屏障；遇到待办记录先释放所有桶再取名称屏障 EX。

### 读者观察与共享租约

读者对 `Stat`、查找、重验证、`getxattr`/`listxattr`、目录枚举、l2s 解析和写入前 capability 检查走无锁观察（对标 gVisor [`sync.SeqCount`](https://github.com/google/gvisor/blob/master/pkg/sync/seqcount.go)）：

1. 写者取桶 EX 后原子加一 `lease`（变奇），释放前再加一（变偶）；写者中途被杀留下的奇数由下一个写者推进为新奇数，或由下一个持 SH / 名称屏障 EX 的访问者补偶。
2. 观察前读取参与桶的 `lease`（要求全偶且 `pending == 0`），读槽与 `statx`，读屏障后复核 `lease` 未变即采用结果；否则释放首轮打开的 FD，按序取 SH 重读。
3. 共享租约下若发现 `pending != 0`，先释放全部桶、取名称屏障 EX 恢复相关记录，再在同一屏障下重取桶完成访问。

### 写者复核与换代重映射

- 已有名字的 `link`/`unlink`/`rename` 先无锁打开目录项识别参与 inode，按升序取 EX 后重开同名并核对身份，变化则放锁重试，不在持锁时追加新桶。
- 访问者发现 `state.generation[桶]` 变化时重新映射 `m` 并立即关闭表 FD；无锁观察在重映射前后检查 `lease`，发现写者活动即丢弃重映射并退回 SH 重读。进程内对旧映射维护读者引用计数，归零时 `munmap`。

---

## 操作恢复

**宿主文件操作与共享映射无法构成单一内核事务。多步操作先写决定记录，进程被杀后下一次访问按观测到的真实状态幂等补完或撤回。**

```mermaid
flowchart TB
    L["1. 按序取得参与桶 EX 排他锁"] --> R["2. 写入待办决定记录"]
    R --> H["3. 执行宿主目录或权限变更"]
    H --> S["4. 更新共享属性槽"]
    S --> C["5. 清除决定记录并释放锁"]
    R & H & S -.->|"进程崩溃中断后再次访问"| V["按宿主真实状态幂等恢复或回滚"]
    V --> C
```

核心判定不变量只有一条（无提交位，所有恢复分支均为幂等赋值，可反复重入）：

> **已经在 guest 命名空间里可见的改动就补完，不可见的就撤回。**

### 哪些操作写记录与何时恢复

单步原子调用（原生 `unlink`/`rename`/`chmod`/`setxattr`）不写记录。多步操作在每个需要发现它的桶各写一份相同 `id` 的副本，恢复时按 `id` 去重并在完成后统一清除：

| 操作 | 副本所在桶 |
|---|---|
| `create` | 父目录桶（暂存节点生成后补入子 inode 身份） |
| l2s 加名、删名 | 目标父目录桶、承载对象桶 |
| l2s 转换、覆盖改名 | 两个父目录桶、承载对象桶 |
| 临时权限 | 目标 inode 桶 |

恢复始终在**名称屏障 EX** 下执行（等待所有 SH 写者结束，绝不接管活操作）：实例打开时仅扫描 `state.pending != 0` 的桶；共享租约遇 `pending != 0` 时恢复与本次 inode 相关的记录；目录改名与挂载源解析前恢复全部记录。路径重定位若需临时补祖先目录 search 位，按祖先桶取 EX（嵌套持桶时若祖先桶被占则不阻塞，避免死锁）。

### 新 inode 创建

全程持名称屏障 SH，分三段避免父/子桶同时持锁：

1. 父桶 EX：写记录 → 创建 `.decorfs-<id>` 暂存节点 → 应用真实 mode → 补入子 inode 身份。
2. 子桶 EX：重置同 ID 旧槽并写非默认 owner。
3. 父桶 EX：复核暂存节点身份 → `RENAME_NOREPLACE` 发布最终名 → 清记录。

| 中断位置 | 观测状态 | 恢复动作 |
|---|---|---|
| 记录之后 | 无暂存节点 | 清记录 |
| 暂存或写 owner 之后 | 暂存节点仍在 | 先清子槽防 ino 复用，再删暂存节点、清记录 |
| 发布之后 | 最终名已指向登记 inode | 清记录，保留文件 |

### l2s 恢复矩阵

| 操作 | 观测状态 | 恢复动作 |
|---|---|---|
| 首次转换 | 承载对象在 / 不在且原名未动 | 在则补齐双别名并置 `links := 2`；不在则清记录 |
| 加名 | 别名在 / 不在 | 在则 `links := base + 1`；不在则 `links := base` |
| 删名 | 别名不在 / 仍在 | 不在则 `links := base - 1`（归 0 删承载对象）；仍在则 `links := base` |
| 覆盖改名 | 目标名已非被覆盖别名 / 仍是 | 已覆盖则 `links := base - 1`（归 0 删承载对象）；未覆盖则 `links := base` |

### 临时权限与无名字 inode

临时补位前记录原 inode、路径与增补位，恢复只撤回本次增补位。无可用路径定位的无名字 inode 留待后续导入原 FD 或再次访问时恢复；同 ID 新 inode 出生时直接清除旧 DAC 记录。恢复仅处理已登记记录，不做全树扫描或后台恢复 Worker。

---

## 原生 VFS 实现与热路径

**decorfs 只有一条文件实现路径：Sentry VFS 直接调用宿主 FD 操作，并按需要合成虚拟属性。** `Host` 管理进程内共享的存储与协调资源，`HostFile` 拥有固定真实 inode 的控制 FD。在 Sentry 里它们位于 VFS 之下；Sentry 之外准备 guest 文件的进程直接使用它们，见[宿主侧调用方](#宿主侧调用方)。

### 对象、职责与生命周期

```mermaid
flowchart TB
    Type["每 Kernel 一个 FilesystemType"] --> Shared["Host：state 页 / 桶表 / 名称屏障"]
    Type --> Mounts["每次挂载的 filesystem"]
    Mounts --> Dentry["dentry：名称与父子关系"]
    Dentry --> Inode["inode：VFS 元数据 / 锁 / 映射"]
    Inode --> Real["hostInode → HostFile：拥有 O_PATH FD"]
    Inode --> Synthetic["合成目录 / socket / pipe"]
    Real --> Shared
    Inode --> Data["共享读写 FD / mmap 引用"]
```

| 对象 | 所有权与关闭 |
|---|---|
| `FilesystemType` / `Host` | 一个 Kernel 的挂载共享 `state` 页、256 个按需打开的桶和名称屏障。关闭时等活跃操作结束，再同步本实例写过的桶并释放资源 |
| `PreparedMount` | 持有已解析来源的一个 `HostFile`。VFS 接纳时消费引用；失败或取消准备时由 `Close` 释放 |
| `filesystem` | 持有该挂载的名称树、inode 编号映射、缓存和同步列表；不复制共享属性存储 |
| `dentry` / `inode` | 多个名字可引用同一 inode。合成 inode 没有宿主文件，宿主 inode 使用明确的 `*hostInode` 类型 |
| `HostFile` | 唯一拥有控制 FD，关闭后立即将 FD 置为无效，重复清理不会关闭已经复用的描述符 |
| 普通文件数据句柄 | inode 共享 read/write 句柄，guest 文件描述分别保存偏移与 flags；追加与定位写入使用同一数据句柄 |
| 映射 | `MmapCachedFile` 持有页引用与数据 FD，最后映射引用释放后回收。拆分读写句柄的真实回退保留页缓存和写回 |
| `specialFileFD` | 只拥有宿主 FIFO/socket 的非阻塞 FD、就绪队列和 checkpoint 管道数据；不承担普通文件定位、追加或 mmap |

checkpoint 恢复时宿主 FD 不进入镜像，按挂载来源和名字重新打开；宿主 inode 的类型身份在重新打开之前仍然存在，所以合成 inode 与"尚未恢复 FD 的宿主 inode"不能用同一个空指针状态表示。详细前提见 [checkpoint](../kernel/checkpoint.md)。

### 热路径

| 路径 | 必要工作 |
|---|---|
| 已缓存普通名称 | 在父目录和原 inode 桶的一次[观察](#读者观察与共享租约)内，以相对父 FD 的 `statx` 核对名字；身份匹配后合成共享属性，不为同一次核对重复打开 `O_PATH` FD |
| 符号链接与 l2s | 在同一次观察内使用统一名称解析器，核对目录项和最终 inode；替换或消失使 VFS 名称缓存失效 |
| 未缓存名称 | 在父目录的观察内打开并固定真实引用；宿主拒绝 search 时取父目录桶 EX 临时补位后重做 |
| 普通读取与直接 mmap | 直接使用真实数据 FD，不读 decorfs 共享状态 |
| 普通写入 | 先观察 guest 文件能力，存在时在 inode 桶 EX 内清除，再写宿主数据 FD，见[扩展属性与文件能力](overview.md#扩展属性与文件能力) |
| 创建、改名、硬链接和删除 | 在参与桶的 EX 内执行宿主步骤；决定记录一次写入，属性落在桶内槽，不包住文件 I/O |
| 目录枚举 | 在目录桶的观察内复用已经打开的共享读 FD，重置位置后取得快照；普通条目只核对身份与类型，不逐项读取 owner/xattr |

名称缓存采用共享重验证：真实宿主 mode、大小和时间按所需路径刷新，虚拟 owner 和 l2s 计数在 inode 桶的观察内读取当前桶表。

### 宿主侧调用方

Sentry 之外也有进程要写 guest 将看到的文件，例如容器引擎在 engine 进程里把镜像层解到层目录、删除不再引用的层目录和 local 卷目录。这类调用方使用同一套 `Host`/`HostFile`，与 Sentry 一样参与[并发协调](#并发协调)与[操作恢复](#操作恢复)，不另写一份 `filesystem/` 的读写。

| 入口 | 作用 |
|---|---|
| `OpenHost(dataDir)` | 打开 `<dataDir>/filesystem/`（首次使用时创建），恢复被杀进程留下的待办操作；用完 `Close` |
| `Host.Resolve(path, readonly)` | 固定绝对路径上的 inode，返回调用方拥有的 `HostFile`；`filesystem/` 内的路径返回 `EACCES` |
| `Lookup` / `ReadDir` / `Stat` / `Readlink` / `Open` | guest 视角的查找、枚举、stat（guest UID/GID、含 l2s 的 nlink）、链接目标和数据 FD |
| `Create` / `Mkdir` / `Mknod` / `Symlink` | 新建 inode：先重置同 ID 的旧属性，再记录非默认 owner |
| `Link` / `Unlink` / `Rename` / `RemoveAll` | 名字变更；宿主拒绝硬链接时走 l2s。`Host.RemoveAll` 与 `HostFile.RemoveAll` 逐项 `Unlink`，补足只读目录缺少的属主权限并释放 l2s 计数与承载对象 |
| `SetStat` / `Chmod` / `SetXattr` / `GetXattr` / `ListXattr` / `RemoveXattr` | mode、时间、owner 与 guest xattr |

调用方传入的 UID/GID 就是 guest 看到的数值。用普通系统调用绕过这套接口的改动与其他绕过者限制相同：新建的 inode 可能继承旧槽，`os.RemoveAll` 会留下 l2s 承载对象。

### 与 Gofer 的取舍

| 机制 | 固定版本 Gofer 的适用范围 | decorfs 的选择 |
|---|---|---|
| inode 实现分派 | 同时支持 LISAFS 和 directfs | 只有宿主 inode 与合成节点，使用具体类型，不维护后端分派 |
| 缓存模式 | 支持独占、写穿和共享来源 | 来源可被其他 Sentry 修改，固定采用共享重验证语义，移除不可达的模式与状态 |
| 数据句柄与 mmap | 共享读写句柄；权限变化后可能拆分，保留映射回退 | 保留这些真实约束与生命周期，直接消费宿主 FD |
| 追加与目录读取 | 追加由本地 inode 锁协调并刷新大小；目录枚举重置并复用读 FD | 使用相同机制，不新增跨 Sentry 追加保证或额外追加 FD |
| `statfs` 类型 | 固定 VFS 标识 | 相同，不用宿主类型暗示完整支持其专有接口 |
| 稀疏属性与操作恢复 | 不承担 | 由 decorfs 内部存储负责，不形成第二套 VFS |

通用 VFS 的权限、挂载、FD 引用和映射接口复用 gVisor；本地宿主操作不经过 Gofer/LISAFS。

### 源码位置

位于 `runtime/core/sentry/pkg/sentry/fsimpl/decorfs/`：

| 文件 | 职责 |
|---|---|
| `mount.go` / `resource_mount.go` / `vfs_fs.go` | 挂载输入、资源目录挂载、Kernel 共享实例、每挂载 VFS 生命周期 |
| `dentry.go` / `inode*.go` / `host_inode.go` | 名称和 inode 身份、元数据、数据句柄与映射 |
| `vfs_*.go` / `xattr_vfs.go` / `revalidate.go` | 路径解析、权限、重验证、创建、名字和属性操作 |
| `regular_*.go` / `handle.go` / `directory.go` / `special_file.go` | 普通数据、数据句柄、目录快照、宿主流 |
| `host_*.go` / `links.go` | 共享协调、固定 FD、原生操作、权限适配和 l2s |
| `store.go` / `metadata_*.go` / `state_page.go` / `operation.go` | 槽、桶表映射与换代、待办记录、`state` 页与恢复判定 |
| `save_restore.go` / `restore_deleted.go` | checkpoint 的保存与重开 |

支持范围和缺口见[使用与能力](overview.md)，效果以[完整程序测量](../../results/filesystem.md)为准。
