# 共享 FD 与内存文件

[异常残留方案 review](memory-file-cleanup-review.md) · [一次性probe](startup-memory.md) · [映射FD](mapping-fd.md) · [缓存FD](cache-fd.md)

**仅需要跨 isolated 的动态内存文件采用探测选择；其他FD按各自用途处理。**

```mermaid
flowchart TB
    Source["sentry创建真实memfd样本"] --> P["Sandbox/probe：原FD共享写回"]
    P --> Choice{"完成的探测结果"}
    Choice -->|"MEMFD"| M["跨isolated动态区：普通memfd"]
    Choice -->|"UNLINKED_FILE"| F["私有普通文件：优先O_TMPFILE<br/>不支持才有名创建→unlink"]
    M --> Shared["systrap共享区 / guest与tmpfs页面"]
    F --> Shared
    Private["sentry进程内私有内存文件"] --> PM["继续普通memfd"]
    Publish["executor已完成缓存包"] --> NDK["ASharedMemory_create"]
    Fetch["已有缓存内容"] --> Existing["原FD + offset/length"]
```

| 对象 | 创建者/传递 | 存放形式 |
|---|---|---|
| systrap共享区 | sentry → executor，一次引导 | 可增长普通memfd；降级时普通文件FD+unlink |
| guest/tmpfs MemoryFile | sentry → executor，沿原映射流程 | 同一后端，保留原pgalloc管理/复用 |
| sentry内部私有MemoryFile | 仅可信进程内部 | 普通memfd，不因系统旧而降级 |
| Publish内容 | executor → sentry，native D-Bus | 所有版本由NDK ASharedMemory_create创建；发布前解除写映射并限制只读 |
| Fetch内容 | sentry → executor，native D-Bus | pending已有内容FD，落盘后原正式文件FD |
| gofer/stdio等普通文件FD | 按原文件/流协议 | 保留文件语义，不套用内存后端探测 |

普通文件降级按[已批准的异常残留方案](memory-file-cleanup-review.md)实现：优先 O_TMPFILE，不支持时在同一跨进程锁保护下创建、unlink和清理。名称不进入数据库。实际内容依然可能使用页缓存、磁盘块与写回；不称为纯内存方案。最后一个FD和映射释放后才完全回收。

```mermaid
flowchart LR
    Create["创建 / 取得FD / unlink"] --> Share["ftruncate扩容 / MAP_SHARED / futex"]
    Share --> Reuse["原pgalloc清零与复用"]
    Reuse --> Release["停止所有引用者"]
    Release --> Close["解除映射 / 关闭最终FD"]
```

打洞成功时可释放文件区间；不支持打洞的旧内核沿pgalloc已有清零回退，保持重用时读取零的语义，但可能保留已分配磁盘块至最终释放。复用空闲stub不等于关闭容器MemoryFile，验收需测磁盘块、RSS/PSS与回收时刻。[原pgalloc释放/清零](../third_party/gvisor/pkg/sentry/pgalloc/pgalloc.go)

Go mobile 已有 API 沿用上游，缺失 NDK API 由 AndroidGoLab/ndk 补充；保留已授权的缓存设备 API 级别 cgo 调用；Rust优先ndk 0.9/ndk-sys/bindgen。后端选择不依赖NDK返回类型、readlink或SDK；失败与取消按 [探测契约](startup-memory.md) 处理。

关闭界面、单独重启 Supervisor 或某个 Sentry 不保证回收全部匿名文件空间：其他进程仍可能持有 FD/映射。只有最后引用释放才完全回收；命名残留清理与匿名文件空间回收分别验收。
