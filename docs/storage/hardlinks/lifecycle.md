# 宿主硬链接兼容 · 生命周期

[l2s 架构](architecture.md) · [文件系统架构](../filesystem/architecture.md) · [统一实施清单](../filesystem/implementation.md)

**计数在共享 DB，承载文件名固定。正常名称操作由 HostFS 协调；没有持久操作日志或崩溃恢复流程。**

## 首次转换

```mermaid
sequenceDiagram
    participant S as Sentry / 原 VFS
    participant H as HostFS / 本地或 Gofer
    participant F as 宿主文件系统
    participant D as rosetta.db
    S->>H: 原 LinkAt(a, b)
    H->>H: 取得名称锁，固定原 inode
    H->>F: 尝试原生 linkat
    Note over H,F: 确认进入模拟分支
    H->>F: 原 inode 移到固定 object_id 名字
    H->>F: 创建 a、b，直接指向承载对象
    H->>D: 短事务插入一行，link_count = 2
    H-->>S: 原文件身份与原接口结果
```

锁内完成名字与计数的正常收尾，完成后才对调用方返回。没有先落库的阶段记录。普通失败尽量撤销本次名称操作；无法安全撤销则返回错误，不删除仍可能被引用的数据。

转换前已经打开的 FD、映射与虚拟属性继续关联原 inode；DB 按真实 dev/ino 找到同一承载对象，不给每个名字分配元数据节点。

## 增删与重命名

```mermaid
flowchart LR
    Delete["删除一个模拟名字"] --> Count["计算剩余模拟名字数"]
    Count --> More{"仍有模拟名字？"}
    More -->|有| Keep["短事务更新计数<br/>保留固定承载文件"]
    More -->|无| Remove["移除承载目录项与计数行"]
    Remove --> FD["原 FD / mmap / 连接继续按真实引用生存"]
```

| 事件 | 处理 |
|---|---|
| 新增名字 | 创建指向固定对象的软链接，短事务增加该行计数；失败局部收尾 |
| 删除一个名字 | 真实 unlink 与计数减少按名称锁协调；剩余名字不改写 |
| 最后模拟名字删除 | 移除承载目录项和计数行；剩余真实硬链接不受影响，虚拟属性另按 inode 生命周期退役 |
| rename 名字 / 父目录 | 目标不变，不改计数或逐路径记录 |
| rename 覆盖 | 维护被覆盖对象；同对象普通 rename 无操作，flags 沿原语义 |
| 容器停止/删除、Supervisor 更替 | 保留共享计数与承载文件；不按进程/容器数量回收 |
| 已打开 FD | 不依赖名字继续存在；最后真实引用释放后内核回收空间 |

Unix socket 的文件系统 O_PATH FD 与监听 FD 分开持有；监听器使用独立、未导出的 Node/ControlFD，避免文件名字删除后原 LISAFS 拒绝 accept。复用原公开引用接口，不改协议。host-uds open/create 位分别生效。

## 错误边界

- DB busy/错误、ENOSPC、rename/symlink/unlink 失败按实际结果处理，普通失败进行局部收尾。
- SQL 事务只保证 DB 内部修改，不承诺与外部目录操作原子提交；既不因采用 DB 就增加恢复系统，也不伪造成功。
- 对已识别的模拟对象，缺少计数、非法数量或无法确定关系时报告错误；不猜测归零后删除文件，不退化为普通用户软链接。
- SIGKILL、断电或宿主绕过 HostFS 删除/移动目录，可能留下行、名字或计数偏差；不自动扫描、重放或清理。

App/Supervisor 不增加 l2s 删除通知或管理入口。三张文件属性/计数表均不含 container_id；容器删除不能清除任何共享记录。

## 验收

| 领域 | 覆盖 |
|---|---|
| 文件语义 | stat/lstat/statx、O_NOFOLLOW/O_PATH、普通符号链接、FIFO、exec 与 proc 路径 |
| 计数 / 身份 | 同 inode 只一行，原生与模拟链接混用；固定承载名字；已有 FD 的 nlink 与最后名字删除 |
| 生命周期 | unlink 两种顺序、rename 覆盖/同对象/EXCHANGE/NOREPLACE、目录改名、原 FD/mmap |
| 共享 rootfs | 两容器、本地/Gofer 保留路径交错操作；容器删除不清计数或承载文件 |
| 普通失败 | EEXIST、EXDEV、ENOSPC、DB busy/错误、回滚失败、不误删其他对象、FD 释放 |
| socket | stream/seqpacket 双名字、原名删除、最后名字删除后的连接与待 accept、完整 teardown |
| 上游 / 性能 | bind_external 全部 8 项；计数事务等待、RPC/SQL/FD、目录变更与普通数据 I/O 分开测量 |

保持原版 ELF、完整子项、256 目标、Jobs2、600 秒及零回退标准；真机性能注明 debug/release。原语探针不算正式实现验收。

host_pty 真实错误、48TiB MapFixed64、实验 io_uring/nftables、TTY 降级不在本功能范围。x64loader 仍是 assets API → 内存/只读 guest tmpfs，l2s 不承载资源副本或 rootfs COW。
