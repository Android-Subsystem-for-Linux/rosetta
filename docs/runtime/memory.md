# 内存文件与 FD

[文档目录](../README.md)

**动态内存文件直接创建普通 memfd。没有产品启动探测、内存后端选择或普通文件 FD 降级。**

```mermaid
flowchart TB
    S["sentry"] --> MF["memfd_create / CLOEXEC<br/>原 pgalloc MemoryFile"]
    MF --> Shared["systrap 共享区"]
    MF --> Guest["guest / 独立 tmpfs 页面"]
    Shared --> E["Worker / executor"]
    Guest --> E
    E --> Pack["完成缓存包<br/>memfd / 写入 / seals"]
    Pack --> Store["D-Bus Store"]
    Store --> S
    S --> Load["Load：pending 原 memfd<br/>或正式缓存文件原 FD"]
    Load --> E
```

| 对象 | 创建 / 传递 | 生命周期 |
|---|---|---|
| systrap 共享区 | Sentry CreateMemFD，原共享布局，经 Binder 一次交付 executor，作为同一关联表的引导条目 | 按原共享区/线程引用释放，可增长，不加内容 seal |
| guest/tmpfs MemoryFile | 普通 memfd，原 pgalloc；通过[映射关联表](../ipc/mapping-files.md)按需批量交付，稳定映射复用 | 扩容、打洞、清零与复用沿上游，不启用磁盘后端 |
| sentry 内部 MemoryFile | 普通 memfd | 原本地生命周期 |
| JIT code arena | executor 自有普通 memfd / 原 W^X 管理 | 不因缓存内容封印改变代码发布机制 |
| Store 内容 | executor 的缓存后台创建 memfd，完成后添加不可变 seals | 同一内容可由 Sentry pending 与读取者持有 |
| Load 内容 | Sentry 返回已有内容 FD + offset/length | 客户端不 fstat/识别后端，读取后关闭 |
| gofer/stdio/正式缓存文件 | 真实普通文件/流 FD | 保留真实文件语义，不视为内存降级 |

memfd_create 失败直接返回真实错误；不按 SDK、readlink、NDK 后端或共享写回试探另一种存储。产品不调用 ASharedMemory_create，不实现 ashmem 大小或保护接口。缓存逻辑长度仍由 Load 协议返回。

```mermaid
flowchart LR
    Create["memfd"] --> Grow["ftruncate / 原 pgalloc"]
    Grow --> Map["MAP_SHARED / 原 futex"]
    Map --> Release["解除各方映射 / 关闭各方 FD"]
    Release --> Last["最后引用消失，内核回收"]
```

仅重启界面或 Supervisor 不保证释放存活 Worker 的引用。没有宿主内存临时目录、O_TMPFILE、命名创建/unlink、flock 或残留扫描；卸载重装清空旧应用数据，不编写清理迁移。

gVisor 上游 pgalloc/memutil 的通用实现保留，包括上游自带 DiskBackedFile 选项；本产品不再选它。只删除为产品 memfd 降级添加的调用、字段与接入补丁，不能误删上游回收/清零能力或其他 Android 兼容。

assets 仍运行时从 API 读取，只进入内存 blob/独立 guest tmpfs。选择 memfd 不改变资源来源、不产生宿主 assets 副本。

映射与缓存分别管理[FD所有权](../ipc/replication.md#fd-所有权)，不共用资源表、封印或读取策略。活跃映射引用不按闲置预算淘汰；闲置索引使用simplelru，只存来源身份与资源编号，不持实际FD或页引用；Sentry只在必要交付期间固定额外dup。闲置数量预算不等于字节预算，源关闭后复制引用仍可能存续到淘汰、Release或断连；最后FD/映射释放才回收。资源来源保持既定assets/memfd契约。
