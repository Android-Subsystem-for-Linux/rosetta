# 文件虚拟属性 · inode 生命周期

[文件系统架构](../filesystem/architecture.md) · [表结构](storage.md) · [l2s 生命周期](../hardlinks/lifecycle.md)

**FileBackend 按真实 inode 管理共享属性，容器不是属性的所有者。tmpfs 不导入 DB，真实 mode 不存 DB。**

```mermaid
flowchart LR
    Native["真实 inode"] --> View["默认 owner 投影<br/>必要覆盖 / 已有 xattr"]
    View --> Alias["跨容器 / hardlink / bind 别名共享"]
    Alias --> Last["确认最后名字删除"]
    Last --> FD["保留原 inode 的 DB 属性<br/>不能据名字消失提前清除"]
    FD --> Close["原 FD / mmap 按内核引用生存"]
    Close --> Retire["原 inode 不再可访问<br/>记录不再代表一个活文件"]
    Retire --> Reuse["确认同 ID 的新 inode 创建时<br/>先重置旧记录，再发布新文件"]
```

| 事件 | 规则 |
|---|---|
| 导入已有文件 | 按真实 dev/ino 读必要覆盖；不初始化整行 mode/ACL |
| 确认实际创建 | 重置该 ID 旧属性；记录非默认 guest owner；O_CREAT 打开已有文件不算新建 |
| hardlink / l2s 转换 | 复用原 inode；内部软链接和承载名字不各建元数据行 |
| rename 名字 / 父目录 | 真实 inode 身份不变，不搬移 DB 路径清单 |
| 最后 unlink / rename 覆盖 | 名字消失不等于 inode 已销毁；不能仅凭 nlink=0 就证明其他进程没有 FD 或属性引用 |
| 容器退出或进程结束 | 原 FD 按内核引用关闭；不删除其他容器仍使用的共享属性、宿主文件或 l2s |
| 删除容器 | 只删除容器管理记录；不按容器清理 file_ownership/file_xattrs/file_links、l2s 或缓存 |

创建、名称操作与元数据登记在同一个文件后端协调；DB 事务不包文件 I/O。确认实际新建 inode 时重置该 ID 的旧关联，内部模拟软链接不当作新的 guest inode。普通失败做局部收尾，实际文件操作与 DB 没有跨系统原子事务。

已打开对象继续用同一 dev/ino 访问 DB，不退回某个容器的私有 snapshot。没有容器或进程存活时，只要文件还有名字，原属性仍然有效；重新启动任意容器后继续读取同一行。

不建立跨进程打开引用账本，因而不承诺精确判断最后一个 FD 关闭的时刻。名称删除不立即清所有权/xattr；确认新 inode 创建时重置该 ID 的旧记录。代价是已销毁 inode 的残留行可能保留到 ID 再次使用，数据库行数不严格等于活 inode 数量；不增加扫描或标记来隐藏这个边界;操作恢复不据此判断最后 FD 关闭。

普通读取和映射不查询属性 DB。写入时必要的 capability 清除以共享 DB 为权威，不采用进程内负缓存，见[共享属性约束](concurrency.md)。

宿主绕过 FileBackend 删除/重建时，保留同类 inode 复用限制；不增加 generation/btime、全树扫描、轮询、内核通知或 abort。两个受管容器通过 FileBackend 操作同一文件属于正常共享访问，不能归入宿主绕行的例外。

出生、名称变化和临时 DAC 使用[操作日志](../filesystem/recovery.md)恢复进程崩溃。真实写入失败不创建磁盘/tmpfs 副本；独立 guest tmpfs 与资源挂载仍随 Kernel 回收。
