# decorfs 的临时权限适配

[decorfs](overview.md) · [所有权与权限](ownership.md) · [操作恢复](recovery.md#临时权限与无名字-inode) · [术语表](../../guide/glossary.md)

**guest root 已通过 guest 授权、却被宿主 owner 位挡住时，decorfs 对 App 本来有权 chmod 的 inode 临时补上所需的 owner 位，执行一次操作后撤回。宿主内核、SELinux、只读挂载和其他限制仍是上限。**

DAC 是按所有者和权限位决定访问的机制。Sentry 以 App UID 访问宿主文件，没有宿主的 CAP_DAC_OVERRIDE，所以 guest 授权已经通过的访问（例如 guest root 读一个 0000 文件）仍会被宿主拒绝。

## 流程

```mermaid
flowchart TB
    V["原 VFS 完成 guest 授权"] --> Try["先执行正常宿主操作"]
    Try -->|成功| Done["原结果"]
    Try -->|权限失败| Gate{"App 自有、缺少所需 owner 位<br/>且挂载允许此适配？"}
    Gate -->|否| Err["返回真实错误"]
    Gate -->|是| Temp["取 inode 桶 EX，写记录<br/>只补所需 owner 位"]
    Temp --> Retry["执行一次实际文件操作"]
    Retry --> Restore["撤回补上的位，清除记录，释放锁"]
    Restore --> Done
```

| 条件 | 规则 |
|---|---|
| 权限判断 | guest 授权在原 gVisor；decorfs 不因收到请求而跳过 guest 权限逻辑 |
| 正常路径 | 不额外 chmod；只在真实权限失败且确有缺失 owner 位时进入适配，任意 EACCES 不是放权理由 |
| 对象固定 | 用持有的原 FD 与 FD-relative/proc-fd 方式操作同一 inode，不会恢复到被替换的路径 |
| 增补位 | 普通文件只补此次需要的 owner r/w，目录补必要的 r/w/x；不为普通文件加执行位，不永久改为 0600/0700 |
| 恢复目标 | 只撤回本次增加的位，不重新加回实际操作已清除的 SUID/SGID；显式 chmod 以请求及实际结果为准 |
| 只读与外部对象 | OCI readonly 不放权；非 App owner、真实 chmod 被拒绝或重试仍失败时返回原宿主结果 |
| 特殊节点 | symlink 不做 Linux 不支持的 chmod；FIFO/socket 先遵守已有策略和非阻塞机制 |
| 已打开的数据 FD | 直接用于读写，不重复调整权限 |

OpenCreate 与新建目录必须实际应用内核计算的 mode，避免 Sentry 进程的 umask 再次改变结果；需要的调整在同一次 decorfs 操作中完成，不留永久的基础 mode。

## 协调与中断

补位、操作和撤回都在该 inode 桶的同一段 EX 内，并先写一条临时权限记录，撤回后再清除。嵌套的父目录调整可能在外层临时权限仍有效时登记内层记录。读者的观察会因租约序号变化在 SH 下重读，看不到临时位，见[并发协调](concurrency.md#写者先查看再加锁复核)。

撤回失败时返回错误并保留记录。进程在撤回前被 SIGKILL 会暂时留下增补位，后续访问先按记录撤回再返回；没有可用名字的 inode 等原 FD 导入或下一次访问，见[操作恢复](recovery.md#临时权限与无名字-inode)。

## 必须接受的效果

- 临时 chmod 产生真实 ctime 变化，ctime 仍采用真实宿主值。
- 宿主程序绕过 decorfs 访问时可以看到临时 mode。
- 真实宿主 ACL 的 owner/mask 联动由宿主 chmod 处理；只补所需 owner 位，不建立 ACL 快照或重写 named/default ACL。
- 共享 rootfs 上的正常 chmod 是共享的真实变更。

PRoot 的 [override_permissions / restore_mode](https://github.com/termux/proot/blob/a179d3e8a4e045aaa1fb8cc3284f23509d96d353/src/extension/fake_id0/fake_id0.c#L388) 在伪 root 路径处理时补 owner 读写位，目录再补搜索位，由当前调用的清理函数逆序恢复；stat 的最终节点不改，显式 chmod 的最终节点保留请求的新 mode。它同样是真实 chmod，多个 PRoot 实例共享 rootfs 时没有额外的崩溃恢复。decorfs 在此基础上加了桶锁和决定记录。
