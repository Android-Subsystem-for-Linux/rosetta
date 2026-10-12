# 宿主硬链接兼容 · 目标方案

[文件系统架构](../filesystem/architecture.md) · [生命周期](lifecycle.md) · [表结构](../metadata/storage.md#file_link_counts) · [统一实施清单](../filesystem/implementation.md)

**文件透明性与异常边界对标 PRoot；承载文件名固定，模拟名字直接指向它，计数存同一个 rosetta.db。每个承载对象一行，不设中间软链接、逐名字账本或恢复系统。**

## 架构

```mermaid
flowchart TB
    Guest["guest 文件操作"] --> S["Sentry：原 VFS / directfs"]
    S --> H["HostFS：同源文件后端"]
    S -->|"保留路径"| L["原 LISAFS"]
    L --> G["Gofer 内 HostFS"]
    G --> H
    H --> Names["宿主 rootfs / bind 中的名字"]
    Names --> Body["files/l2s/root_key/object_id<br/>固定名字，原 inode"]
    H --> Body
    H --> DB[("rosetta.db<br/>file_link_counts：一组一行")]
    DB --- Body
```

运行期在 HostFS 内闭环，directfs 与 Gofer 保留路径使用同一份代码。App、Supervisor 不增加 l2s 管理接口。计数归共享 rootfs 的承载对象，不按容器分区，也不随容器退出或删除而回收。

## 固定布局

```text
<dataDir>/files/l2s/<root_key>/
├── lock                  按根协调名称操作
└── <object_id>           原 inode，名字不随计数改变

宿主 rootfs/a ─┐
               ├── 宿主软链接 ──→ <root_key>/<object_id>
宿主 rootfs/b ─┘

DB：这个 object_id 的 link_count = 2
```

| 名称 | 含义 |
|---|---|
| root_key | 由实际宿主根目录 FD 的 dev/ino 组成；共享同一根时复用，不是 container_id |
| object_id | 随机唯一对象标识，作为固定承载文件名；不是内容哈希或 guest inode 号 |
| link_count | 指向该对象的模拟名字数量；不统计承载目录项、真实硬链接、FD、映射或容器 |
| 宿主软链接 | 直接指向固定承载文件的绝对宿主路径，由后端识别；guest 仍看到原文件类型 |

HostFS 在入口解析 dataDir 的实际路径；Android 的 /data/user/0 与 /data/data 别名使用同一内部目录，不按路径拼写建立另一套范围。rootfs 子目录 bind 复用所属根；已转换 inode 按 DB 身份复用原承载对象，不因另一条挂载连接重复搬移。集中目录在 rootfs 树外，不放 cache/code_cache、不挂进 guest；宽泛 bind 隐藏内部目录，直接导出内部对象被拒绝。

## 一张计数表

完整字段与约束只在[存储契约](../metadata/storage.md#file_link_counts)定义：object_id、root_key、host_dev/host_ino、link_count。它记录对象位置、原身份和数量，不登记每个软链接的路径或 inode。

```mermaid
flowchart LR
    Add["新增第三个名字"] --> Alias["创建软链接<br/>直接指向固定对象"]
    Alias --> Count["短 DB 事务<br/>link_count：2 → 3"]
    Count --> Keep["承载文件不改名<br/>已有名字不改写"]
```

正常增删只修改目录项和一行计数。普通名字或父目录 rename 不改变计数；rename 覆盖另一个模拟名字时维护被覆盖对象。

若原 inode 还有真实硬链接，guest nlink 由 `真实 nlink - 承载目录项数 + link_count` 得到。最后一个模拟名字删除时移除承载目录项与计数行；余下真实硬链接和已打开 FD 按原 inode 生存。

## 文件语义

| 操作 | 行为 |
|---|---|
| link | 未转换文件先尝试原生 linkat；明确的宿主拒绝后，在确实能移动原 inode、创建软链接的范围内模拟；已有对象复用同一行 |
| stat / open / getdents | 原对象类型、dev/ino、正确 nlink；O_NOFOLLOW/O_PATH 不把模拟名字当普通软链接 |
| readlink | 原对象本身若是用户软链接，返回其原内容；内部承载路径不暴露 |
| read / write / mmap | 原真实数据 FD，不为计数逐次查 DB，不复制文件内容 |
| unlink / rename | 名字和计数由同一后端协调；同对象普通 rename 保持 Linux 无操作语义 |
| exec / proc 路径 | 保留 guest 使用的名字 |

目录硬链接仍禁止。FIFO、Unix socket、设备节点与 host-uds/host-fifo 沿现有策略。EXDEV、EEXIST、ENOENT 等真实错误不被模拟吞掉；遵守统一 DAC 和真实宿主访问上限，不用内容复制或 COW 绕过限制。

## 并发与异常

按根锁覆盖名称操作和必要计数提交；多根按固定顺序取锁。SQL 事务只处理计数/必要属性，不包文件 I/O 或 RPC。SQLite 的数字更新不能代替名称锁，也不让文件系统与 DB 成为一个原子事务。

普通失败做局部收尾，无法安全完成时报告错误并保留数据。SIGKILL、断电、宿主绕行操作可能留下偏差；对齐 PRoot 等级，不新增日志、启动重放、全树扫描或自动修复。具体生命周期见[下一页](lifecycle.md)。

参考 [PRoot link2symlink](https://github.com/termux/proot/blob/a179d3e8a4e045aaa1fb8cc3284f23509d96d353/src/extension/link2symlink/link2symlink.c)的原 inode 移动与 guest 呈现方式，采用独立 Go 实现；DB 计数不引入 ptrace 或新的 LISAFS 协议。
