# NT 同步设备

[文档目录](../../README.md) · [内核装配](capabilities.md) · [测试与复现](../../testing/ntsync-validation.md) · [术语表](../../guide/glossary.md)

容器通过 `/dev/ntsync` 使用 Linux 的 NT 同步接口。NT 指 Windows NT；Wine 等程序用这些同步原语实现 Windows 的信号量、递归互斥量和事件。设备由 Go 编写的 `runtime/core/sentry/pkg/sentry/extensions/ntsync` 提供，在 gVisor Sentry 内执行；Android 宿主无需 ntsync 模块，guest 程序使用标准 ioctl，无需改调用接口。

## 接入与生命周期

```mermaid
flowchart TB
    Guest["guest open(/dev/ntsync) 与 ioctl"] --> VFS["gVisor VFS / FDTable"]
    VFS --> Instance["每次 open 创建独立 ntsync 实例"]
    Instance --> Objects["派生同步对象匿名 FD<br/>信号量 · 互斥量 · 事件"]
    Objects --> Wait["等待队列登记与原子状态获取"]
    Wait --> Task["gVisor Task 阻塞等待<br/>（绑定 guest 时钟 · 信号中断 · 取消）"]
```

`boot.registerFilesystems` 在挂载设备文件系统前注册设备。上游 devtmpfs 根据注册项创建权限为 `0666` 的字符设备节点；设备号由当前 VFS 动态分配，不依赖 Android 的设备号。

| 对象 | 生命周期与作用域 |
|---|---|
| 设备实例 | 每次 `open` 独立创建；`dup`、`fork` 和 `SCM_RIGHTS` 传递保留原实例 |
| 同步对象 | 创建 ioctl 返回带 `FD_CLOEXEC` 的可读写匿名 FD；对象持有实例引用 |
| 等待 | 为全部输入 FD 保持引用，其他线程关闭 FD 不会撤销已登记的等待 |
| 释放 | 最后一个 FD 或在途操作引用释放后回收；不写数据库或宿主文件 |

一次等待只能使用同一设备实例创建的对象。重新打开 `/dev/ntsync` 得到的新实例不能等待旧实例的对象，即使调用者属于同一进程。对象可以经 guest FD 传递机制在进程间共享。

## 同步语义

实现以 Linux 官方 `drivers/misc/ntsync.c`、UAPI 和原版 selftests 为依据；固定来源见[测试输入来源](../../testing/ntsync-validation.md#测试输入来源)。

| 接口 | 行为 |
|---|---|
| 信号量创建、释放、读取 | 32 位计数与上限；溢出返回 `EOVERFLOW` 且不改状态 |
| 互斥量创建、解锁、读取 | 调用者指定 owner 标识，同 owner 可递归获取；错误 owner 返回 `EPERM` |
| `MUTEX_KILL` | 显式标记 owner 死亡；不根据 guest 线程退出自动推断；后续获取完成但返回 `EOWNERDEAD` |
| 事件创建、set、reset、pulse、读取 | 自动重置事件一次唤醒一个等待；手动重置事件保持有信号状态；pulse 原子完成唤醒并恢复无信号状态 |
| `WAIT_ANY` | 最多 64 个普通对象，原子获取一个；允许重复对象，初始检查按索引顺序 |
| `WAIT_ALL` | 全部对象同时可获取时才一起获取；否则一个也不获取；包含 alert 在内的重复对象返回 `EINVAL` |
| alert | 可独立结束等待，输出索引等于普通对象数量；初始检查优先普通对象 |
| 超时 | guest MONOTONIC 或 REALTIME 的绝对纳秒期限；`UINT64_MAX` 无限等待；超时返回 `ETIMEDOUT` |
| 信号 | 通过 Task 阻塞机制保留 Linux 的中断与 `SA_RESTART` 语义；已完成的获取优先于并发信号或超时 |

未知 ioctl 返回 `ENOTTY`，非法等待标志、非零 pad、零 owner、非法对象或跨实例对象返回 `EINVAL`。输入复制失败不执行操作；已提交操作的输出复制失败返回 `EFAULT`，不回滚对象获取或状态修改。等待成功只写回 `index`，互斥量解锁只写回旧递归计数，遵循 Linux UAPI 的输入输出字段范围。

## 并发与边界

普通对象操作仅取得对象锁。对象上存在 `WAIT_ALL` 时，相关操作进入实例的多对象协调锁；协调者通过对象锁交接取得状态访问权，按原子获胜标记确保一次等待只能完成一次。唤醒方在锁内直接取得对象并提交状态，再通知 Task；因此 pulse 后的 reset 不会让已经完成的获取丢失。所有 guest 内存复制和 Task 睡眠均在同步锁外进行。

扩展只使用 gVisor 公开的 VFS、匿名 FD、Task、时钟和用户内存接口，不修改 gVisor 子模块。对象属于当前 Sentry 的 guest 内核，不访问宿主 ntsync，也不向宿主或另一容器导出同步对象。

时间命名空间仍取决于 gVisor：当前上游没有 `CLONE_NEWTIME` 和 `/proc/self/ns/time`，本扩展不增加该能力。官方时间命名空间子项会按原测试规则跳过；其余超时使用当前 guest 时钟。ntsync 设备实例与同步对象均标注 `// +stateify savable`，随 Sentry [checkpoint 与 restore](checkpoint.md) 一起保存和恢复，不写独立数据库或宿主文件。
