# decorfs 的存储布局

[decorfs](overview.md) · [并发协调](concurrency.md) · [操作恢复](recovery.md) · [术语表](../../guide/glossary.md)

**decorfs 的共享状态全部在 `<dataDir>/filesystem/`：一页 `state` 协调跨进程可见性，256 个桶目录各有一个 `m` 映射文件保存 owner、guest xattr、l2s 计数和待办记录，l2s 承载对象也放在桶目录里。** `filesystem/` 与 `files/` 位于同一应用数据目录下。

```
<dataDir>/filesystem/
  state                  4096 B，mmap，永不替换
  000..255/m             表头 1 页（含 8 条待办记录）+ 槽数组 + arena
  000..255/m.new         重写时的临时文件，下次重写复用
  000..255/<object_id>   l2s 承载对象（原 inode）
```

## 桶号与对象名

- 桶号是三位补零的十进制数。哈希固定为 FNV-1a 64：依次输入 `LE64(host_dev)`、`LE64(host_ino)` 的 16 个字节，没有随机种子，结果 `% 256` 即桶号。
- `object_id` 是首次 l2s 转换时生成的 128 位随机标识，用其十六进制字符串作文件名，不随计数、名字、容器或进程改变。十六进制的对象名与十进制的桶号是两回事。
- 初始化创建全部 256 个目录，已有目录保持原样。桶目录长期保留，空了也不删除重建；目录内没有额外锁文件，目录本身就是[桶锁](concurrency.md#协调原语)的载体。
- dataDir 规范化到真实路径，`/data/user/0` 与 `/data/data` 不形成两套桶。私有目录在 rootfs 树外；宽泛 bind 按其父目录的 dev/ino 与名字隐藏它（查找为 ENOENT，枚举不列出），直接导出被拒绝。

## state 页

| 偏移 | 类型 | 内容 |
|---:|---|---|
| 0 / 4 | `u32` / `u32` | magic `AFS1` / version；首次初始化先写版本，最后发布 magic |
| 8 | `u64[4]` | `created`：该桶已有 `m` |
| 72 | `u16[256]` | `pending`：该桶的待办记录数（两个一组打包进 32 位字，CAS 更新） |
| 584 | `u32[256]` | `generation`：`m` 的换代计数 |
| 1608 | `u32[256]` | `lease`：租约序号，写者持桶 EX 期间为奇数 |

`state` 是唯一永不替换的共享文件，任何进程的映射在整个生命周期内有效。读者怎样使用 `lease` 与 `pending` 见[观察与共享租约](concurrency.md#读者观察与共享租约)。

## m 文件

| 区间 | 内容 |
|---|---|
| `[0,4096)` | 表头：magic、version、capacity、used、arena 高水位、waste、`records[8]`（自偏移 64 起，每条 160 B） |
| `[4096, 4096+capacity×128)` | 槽数组，按 `(dev,ino)` 开放寻址，墓碑保留探测链 |
| `[4096+capacity×128, arena)` | arena：guest xattr 值、记录里的路径与名字 |

**没有槽就是没有覆盖。** 新 inode 出生时若 guest uid/gid 与宿主投影一致，就不建槽，常见文件因此完全不碰表。

### 槽

槽 128 B，是两份 64 B 副本，互为上一次的完好值：

| 偏移 | 字段 |
|---:|---|
| 0 | `u64 gen`（偶数为完整，奇数为写中） |
| 8 / 16 | `dev` / `ino` |
| 24 / 28 | `uid` / `gid` |
| 32 | `links`（0 表示未被 l2s 转换） |
| 36 | `flags`（uid/gid 覆盖位、墓碑） |
| 38 | `u16 crc` |
| 40 / 44 | xattr blob 的偏移与长度 |
| 48 | `object[16]` |

写入落到非权威的那份副本：gen 置奇数，写 payload，写 crc，gen 置偶数。进程在中间被杀时，另一份仍是上一个完好值，读者不会丢掉已经提交的属性。

### xattr blob

`u32 count` 后接重复的 `{u16 nameLen, u32 valueLen, name, value}`。单值上限是 `XATTR_SIZE_MAX`，读返回 `ENODATA`／`ERANGE` 的语义与 Linux 相同。替换值时追加新 blob，旧长度计入 waste，由下一次重写回收。

### 待办记录

每条 160 B：kind、mode、base 计数、随机 id、参与者 inode、承载对象 id，以及指向 arena 的路径与名字。写入先落 body，后写 crc；清除先写 crc=0，中途被杀留下的是无效记录，不会让上一条记录复活。清除时记录的路径与名字计入 waste。哪些操作写记录、副本放在哪些桶见[操作恢复](recovery.md#哪些操作写记录)。

## 扩容与换代

插入会使槽占用超过 3/4，或 arena 空间不足时，写者在桶 EX 内构建 `m.new`，复制存活槽、属性值和待办记录。新文件 `fsync` 后，先推进 `generation`，再用 `rename` 替换 `m` 并同步目录。`rename` 是提交点：写者在提交前退出，读者重开原表；提交后退出，读者重开新表。其他进程怎样发现并安全地重新映射见[换代与重映射](concurrency.md#换代与重映射)。

## 同步与持久化

属性写入依赖 `MAP_SHARED` 写回，保证范围是进程崩溃后的恢复。设备掉电或内核崩溃时，属性表与宿主目录之间没有逐操作的原子落盘保证；原生普通 write 也不变成每次同步写入。

| 时机 | 同步什么 |
|---|---|
| guest `fsync` | 真实 FD，再持该文件的桶 SH，映射当前代并 `msync`，其中也包括其他进程已经提交的写入；同步前先撤回临时权限 |
| guest `fdatasync` | 只同步真实 FD 的数据 |
| 实例关闭 | 只同步本进程取得过 EX 的桶，不取租约。这些写入要么还在本进程映射的文件里，要么已被替换它的进程复制进新表，新表在 `rename` 前已经 `fsync`；关闭因此不会等待其他进程长期持有的桶 |

`state` 与 `m` 的布局只在同一次构建内兼容；部署方式是卸载重装，不做跨构建迁移。
