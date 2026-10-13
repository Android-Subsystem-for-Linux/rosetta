# 文件后端与 gVisor 接缝

[目标架构](architecture.md) · [实施与清理](../../development/validation.md#宿主文件系统验收)

**FileBackend 接管文件操作的数据来源；Sentry 保留 guest 内核算法。接缝按操作分组，不把 SQL 分支散落到 stat、chmod 和权限检查内部。**

## 具体职责

```mermaid
flowchart LR
    Input["文件请求"] --> Backend["FileBackend：解析原对象 / 执行文件操作"]
    Backend --> Raw["原生 stat / FD / chmod"]
    Backend --> Owner["必要的 UID/GID 覆盖"]
    Backend --> Xattr["现有 guest xattr DB"]
    Backend --> L2S["l2s 名字处理 / DB 计数"]
    Raw --> Result["同一份文件结果 / errno"]
    Owner --> Result
    Xattr --> Result
    L2S --> Result
    Result --> Front["directfs 或原 LISAFS 前端"]
```

后端返回真实 inode 身份、真实 mode、链接数及必要的 guest UID/GID。最后名字删除后已有 FD 的 nlink=0 是真实结果,树内不能改成“不支持链接数”的默认 1;仅请求 NLINK 的 FD stat 也须刷新后端。内部检查 App 是否拥有文件时使用原始宿主 stat，不能拿投影后的 UID/GID 当宿主权限凭证。

## 后端边界

下表定义文件操作契约，不是新增跨语言消息。FileBackend 只使用 Go 接口，不增加配置镜像或元数据 RPC。

| 操作族 | 输入 | 结果 |
|---|---|---|
| Root / Lookup / Stat | 根或父目录引用、名字、原 flags / mask | 固定原 inode 的文件引用、合成后的 stat；l2s 名字呈现原类型 |
| Open | 文件引用、原 open flags | 真实数据 FD；读写权限仍由实际打开结果决定 |
| Create / Mkdir / Symlink / Mknod | 父引用、名字、guest mode/UID/GID 与原类型参数 | 原创建结果、必要所有权登记及可用 FD；完成前不向前端发布 |
| SetStat | 文件引用、原属性 mask 和值 | UID/GID 更新虚拟所有权；mode/size/time 真实执行；保留部分成功与原 errno |
| Link / Unlink / Rename | 源/目标引用、名字和原 flags | 原生或 l2s 名字操作、file_links 短事务和节点退役；不改承载文件名 |
| Sync | 固定文件引用、可用数据 FD、fsync/fdatasync 范围 | 原生同步结果；fsync 另同步虚拟属性 DB，错误直接返回 |
| Getdents / Readlink | 目录或文件引用 | guest 名字、原对象类型与身份；隐藏内部 l2s，不泄露宿主目标 |
| Get/Set/List/RemoveXattr | 文件引用、现有名称/值/flags/size | 已有 guest xattr 字节值与错误规则 |
| Socket | 原类型、名字、策略和连接参数 | 原监听/连接 FD；宿主操作使用 App 身份，失败清理核对原 dev/ino |

挂载源解析先固定原文件引用,Gofer 在连接生存期持有它并从该引用捐赠 FD。Root 接收该原 FD，按固定 inode 导入；源名字随后被删除也不使 FD 失效。内部 l2s 路径的直接导出在 Gofer 解析挂载源时拒绝，不把 FD 导入误当成重新按路径打开。

文件引用拥有对应的原生 FD 与后端引用；不另建以裸 FD 数字为权威的全局关联表。数据 FD 继续接入原 DataFD/MapFile 契约；关闭、失败交付和重复引用按原所有权处理。

## 树内接缝的必要性

原 directfs 的 inode 类型及方法是包内实现，直接调用 openat/statx/fchown/getdents 等。Gofer 的公开 `ConnectionImpl` 只能替换 RPC 服务端，拦不到这些本地调用。仅把 DB 搬进 Gofer，会让 directfs 绕过虚拟属性和 l2s。

因此在 `pkg/sentry/fsimpl/gofer` 增加可选的文件后端接缝，路由上述操作；具体 FileBackend 代码在 core。未提供后端时执行原 directfs/LISAFS 逻辑，不改变上游默认语义。后端错误直接返回，不能改走未经适配的原生路径。

已接入 BackendFile 的根导入、属性刷新和路径重验证由树外 FileBackend 处理宿主版本兼容，无后端分支保留上游 unix.Statx。产品 Gofer 不执行原 fsgofer 文件操作，`runsc/fsgofer/lisafs.go` 保持上游。未接入后端的大小刷新、恢复及 stdio/PTY、向量 I/O、内存屏障仍使用[独立宿主兼容](../../gvisor/hostcompat.md)，对应兼容调用保持独立;显式同步另由 BackendFile.Sync 处理。

| 原调用点 | 必须接入的原因 |
|---|---|
| newDirectfsDentry / getHostChild / doRevalidationDirectfs | 初次导入和重验证都要得到同一份 UID/GID、l2s 类型与 inode；只改 stat 返回函数会漏掉查找 |
| updateMetadataLocked | 即使用已有读写 FD 取 stat，也不能绕过属性后端 |
| openHandle / openCreate / getCreatedChild | 原代码直接 openat 和 fchown；需保留真实打开结果，并完成必要 owner 登记后发布 |
| chmod / prepareSetStat / setStatLocked | mode/size/time 真实执行，UID/GID 虚拟化；不能继续截走 MODE 写 DB |
| getDirentsLocked / readlink | 原目录项会暴露宿主软链接，需要在文件层呈现原对象 |
| inode_impl 的 Link/Unlink/Rename 分派 | 名字操作必须调用同一 l2s 实现，不能一边本地修改、一边等待 Gofer 修正 |
| get/set/list/removeXattr | DB 作为本地文件属性后端，不由 VFS 再做另一层覆盖；不扩展 LISAFS 值字段 |
| bindAt / connect 与 Gofer 后端 | 保留原 socket RPC/FD 生命周期，真实宿主凭据与普通 guest owner 分开 |

这些接缝的目标是完整拦住文件操作，不是逐个扩大 VFS 的元数据模型。无需适配的 statfs、锁和数据 FD 行为仍复用原实现；热数据读写不引入通用代理层。

| 树内保留 | 树内撤掉 |
|---|---|
| 原 VFS 权限、sticky/SGID、inode 缓存及 FD 生命周期 | 完整 GuestMetadata 权限快照与 DB 变更代理 |
| 文件操作到可选后端的接缝 | 虚拟 mode、ACL、持久 ctime/revision 的覆盖逻辑 |
| guest xattr namespace 授权及必要 capability 清除接入 | 只更新 DB 的 chmod、固定 0600/0700 创建替代 |

trusted.* 与 security.capability 的 guest 授权及清除规则仍须覆盖；移动存储层不意味着这些语义自动由普通宿主 FD 完成。写入的必要权限清除读取共享 capability 状态，不用进程内空值跳过；不存在时不发起 SQLite 写事务，不加载其他 xattr。普通读取与映射的数据路径不进入属性存储。

guest xattr 的本地后端也处理 symlink/socket 的 inode 属性，不因原生 fgetxattr 不接受 O_PATH 就把 DB 值转送 Gofer。保留现有本地值能力，不修改 LISAFS。FIFO/设备节点同样沿已有产品策略适配；不能直接继承原 directfs 的 mknod 限制而丢掉现有 FIFO 能力。

## 本地与 RPC 的一致性

- primary 路径为 directfs；挂载 FD、socket 等保留的上游 RPC 由 Gofer 的同源 FileBackend 实现。
- 元数据调用点全部走后端，不能一部分读原 stat、一部分读 DB 后再由 VFS 覆盖。
- 目录变更与临时 DAC 适配共用[固定 256 桶](../hardlinks/locking.md)；父目录及对象均按真实 dev/ino 选桶，跨进程使用桶目录 flock，多个桶排序、去重后取得。
- 只在实际执行操作的后端持锁。选定 RPC 后由服务端加锁，不在客户端持同一根锁等待 RPC，避免两端互锁。
- DB 事务保持短小，不包文件 I/O、RPC 或等待；计数与必要属性使用同一存储实现，通过[操作日志](recovery.md)恢复中断,读者在交付前恢复相关未完成状态。
- 宿主挂载采用上游 InteropModeShared（cache=remote_revalidating）；文件属性读取从共享 DB 取得，不把进程内副本当永久权威。不增加持久 revision、数据库通知或轮询。具体一致性约束见[共享属性](../metadata/concurrency.md)。

Stat 按所需字段组合属性；Getdents 的类型/inode 处理不为每项加载虚拟 owner/xattr。普通数据 FD 的读写和 mmap 继续原路径，不经过通用数据代理;必要 KillPriv 使用已有共享属性查询。元数据路径的 DB 成本与减少的 RPC 必须分别测量，不能提前宣称净收益。

独立 tmpfs、proc、sysfs 等继续使用原文件系统，不接 FileBackend DB。assets 的只读运行挂载也不转为宿主资源文件。
