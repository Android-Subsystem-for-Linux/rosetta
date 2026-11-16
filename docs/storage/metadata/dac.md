# 伪 root 的宿主 DAC 适配

[文件系统架构](../filesystem/architecture.md) · [所有权与 ACL](overview.md) · [术语表](../../guide/glossary.md)

**只适配 App 本来有权 chmod 的 inode；实际宿主内核、SELinux、只读和其他限制仍是上限。**

## PRoot 的实际做法

[override_permissions / restore_mode](https://github.com/termux/proot/blob/a179d3e8a4e045aaa1fb8cc3284f23509d96d353/src/extension/fake_id0/fake_id0.c#L388)在伪 root 路径处理时补 owner 的读写位，目录再补搜索位；通过当前调用的清理函数逆序恢复。stat 的最终节点不这样改；显式 chmod 的最终节点按请求的新 mode 保留。

这些是真实 chmod，不是修改虚拟权限记录。多个 PRoot 实例也可能共享 rootfs；这种共享不提供额外的崩溃恢复保证。

## decorfs 的操作范围

```mermaid
flowchart TB
    V["原 VFS 完成 guest 授权"] --> Try["先执行正常宿主操作"]
    Try -->|成功| Done["原结果"]
    Try -->|权限失败| Gate{"App 自有 / 缺少所需 owner 位<br/>且挂载允许此适配？"}
    Gate -->|否| Err["返回真实错误"]
    Gate -->|是| Temp["固定 inode；保存 mode<br/>只补所需 owner 位"]
    Temp --> Retry["执行一次实际文件操作"]
    Retry --> Restore["恢复 mode；释放临时引用与锁"]
    Restore --> Done
```

| 条件 | 规则 |
|---|---|
| 权限判断 | guest 授权在原 gVisor；decorfs 不因收到请求而跳过 guest 权限逻辑 |
| 正常路径 | 不额外 chmod；只在真实权限失败、且确有缺失 owner 位时进入适配 |
| 对象固定 | 用持有的原 FD 与已有 FD-relative/proc-fd 方式操作同一 inode，不能恢复到被替换的路径 |
| 增补位 | 普通文件只补此次需要的 owner r/w；目录补必要 r/w/x；不为普通文件自动加执行位，不永久改为 0600/0700 |
| 恢复目标 | 撤回本次临时增加的权限位；不重新加回实际操作已清除的 SUID/SGID。显式 chmod 以请求及实际结果为准，不能再恢复成旧 mode |
| 只读 / 外部对象 | OCI readonly 不做临时放权；非 App owner、真实 chmod 被拒绝或重试仍失败，返回原宿主结果 |
| 特殊节点 | symlink 不做 Linux 不支持的 chmod；FIFO/socket 先遵守已有策略和原非阻塞机制 |
| 作用域 | 仅执行必要的宿主步骤及恢复日志，不等待普通文件内容 I/O 或 Binder/RPC；嵌套权限调整可能等待短 SQLite 写事务，普通已打开 FD 的读写不重复调整权限 |

临时适配与显式 chmod、l2s 名称操作按[真实 inode 的桶](../hardlinks/locking.md)协调；SH 权限失败时先释放，再按排序后的完整集合取得 EX 并复核。单次权限调整先登记日志，恢复权限后再删除日志；嵌套的父目录调整可能在外层临时权限仍有效时登记内层日志。相关读者由名称屏障和桶锁阻挡，SQLite 等待受 busy timeout 限制。恢复失败须报告并保留操作记录，由后续访问恢复，不能伪造成功或建立后台修复服务。

这里适配的是已经通过 guest 授权、但因 Android 身份与 guest 所有权不同而被宿主 owner 位阻挡的请求；不能把任意 EACCES 当作放权理由。OpenCreate/新建目录必须实际应用内核计算的 mode，避免 Sentry 的进程 umask 再次改变结果；必要调整在同一次 decorfs 操作中完成，不留永久基础 mode。

## 必须接受的效果

临时 chmod 会产生真实 ctime 变化；宿主绕过 decorfs 访问时可以观察到临时 mode；进程在恢复前被 SIGKILL 可能暂时留下增补位。[操作记录](../filesystem/recovery.md)使后续访问先恢复再返回；无可用名字的 inode 等待原 FD 导入或下一次访问。ctime 仍采用真实宿主值，没有启动全树扫描。

真实宿主 ACL 的 owner/mask 联动由宿主 chmod 处理。只补所需 owner 位，不为适配另外建立 ACL 快照或重写 named/default ACL。共享 rootfs 上的正常 chmod 是共享的真实变更，可见时机仍受原缓存契约约束。

API26/36 上 O_PATH、目录、删除后的 FD、l2s 移动、恢复失败与并发均需定点验证；源码审计不能替代这些实际路径验证。
