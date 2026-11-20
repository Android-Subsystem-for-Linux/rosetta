# decorfs 属性存储

[文件系统架构](../filesystem/architecture.md) · [所有权](overview.md) · [生命周期](overview.md#inode-生命周期) · [术语表](../../guide/glossary.md)

**一页 `state` 协调跨进程可见性，每个桶一个 `m` 映射文件保存 owner、guest xattr 与 l2s 计数。** `filesystem/` 和 `files/` 位于同一应用数据目录下。

```
<dataDir>/filesystem/
  state            4096 B，mmap，永不替换
  000..255/m       表头 1 页（含 8 条待办记录）+ 槽数组 + arena
  000..255/<object-id>   l2s 承载对象（原实现不变）
```

## state 页

| 偏移 | 类型 | 内容 |
|---:|---|---|
| 0 / 4 | `u32` / `u32` | magic `AFS1` / version；首次初始化先写版本，最后发布 magic |
| 8 | `u64[4]` | `created`：该桶已有 `m` |
| 72 | `u16[256]` | `pending`：该桶待办记录数（两个一组打包进 32 位字，CAS 更新） |
| 584 | `u32[256]` | `generation`：`m` 换代计数 |
| 1608 | `u32[256]` | `seq`：槽写入序号 |
| 2632 | `u32[256]` | `synced`：已 msync 到的序号 |

它是唯一永不替换的跨进程文件，所以任何进程的映射在整个生命周期内有效。读路径先看 `pending`：为 0 就不必怀疑桶里有未完成操作。

## m 文件

| 区间 | 内容 |
|---|---|
| `[0,4096)` | 表头：magic、version、capacity、used、arena 高水位、waste、`records[8]`（自偏移 64 起，每条 160 B） |
| `[4096, 4096+capacity×128)` | 槽数组，按 `(dev,ino)` 开放寻址，墓碑保留探测链 |
| `[4096+capacity×128, arena)` | arena：guest xattr 值、记录里的路径与名字 |

槽 128 B = 两份 64 B 副本，互为上一次的完好值：

| 偏移 | 字段 |
|---:|---|
| 0 | `u64 gen`（偶=完整，奇=写中） |
| 8 / 16 | `dev` / `ino` |
| 24 / 28 | `uid` / `gid` |
| 32 | `links`（0 = 未被转换） |
| 36 | `flags`（uid/gid 覆盖位、墓碑） |
| 38 | `u16 crc` |
| 40 / 44 | xattr blob 的偏移与长度 |
| 48 | `object[16]` |

写入先落到**非权威**的那份副本：gen 置奇数、写 payload、写 crc、gen 置偶数。进程在中间被杀时，另一份仍是上一个完好值，读者不会丢掉已经提交的属性。

**没有槽就是没有覆盖。** 新 inode 出生时若 guest uid/gid 与宿主投影一致，不留槽；这既是空间上的常态，也让常见文件完全不碰表。

## xattr blob

`u32 count` + 重复的 `{u16 nameLen, u32 valueLen, name, value}`。单值上限仍是 `XATTR_SIZE_MAX`，读返回 `ENODATA`/`ERANGE` 的语义不变。替换值会追加新 blob 并把旧长度记入 waste，由下一次重写回收。

## 待办记录

每条 160 B：kind、mode、base 计数、随机 id、参与者 inode、承载对象 id，以及指向 arena 的路径/名字。写入先落 body 后写 crc；**清除先写 crc=0**，中途被杀留下的记录是"无效"，不会让上一条记录复活。清除时记录的路径与名字计入 waste，与旧 xattr 值一样由下一次重写回收。

同一决定在每个需要发现它的桶里各存一份副本（create 只有父目录桶，l2s 操作还有承载对象桶），用同一个 id 关联。恢复按副本去重，清除时全部退掉。

## 扩容与换代

插入将使槽占用超过 3/4，或 arena 空间不足时，写者在桶排他租约内构建 `m.new`，复制存活槽、属性值和待办记录。新文件完成 `fsync` 后，先推进 `generation`，再用 `rename` 替换 `m` 并同步目录。`rename` 是提交点。写者在提交前退出，读者重开原表；提交后退出，读者重开新表。临时文件由下次重写复用。

## 同步

槽写入推进 `state.seq[bucket]`。guest `fsync` 持该文件的桶共享租约，打开当前代的映射，完成 `msync` 后将 `synced` 置为本次同步的 `seq`。关闭时按同一规则逐个回写脏桶，其他桶可以并发写入。普通写入依赖共享映射，设备掉电可能丢失尚未同步的数据。

`state` 布局与 `m` 的槽/记录布局只在同一次构建内兼容；部署是卸载重装，不做跨构建迁移。
