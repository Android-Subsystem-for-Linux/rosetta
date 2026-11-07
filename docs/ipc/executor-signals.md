# 执行端信号

[文档目录](../README.md) · [Binder 引导](binder.md) · [systrap 接缝](../gvisor/systrap.md) · [术语表](../guide/glossary.md)

Sentry 通过非阻塞 pipe 触发 Linux 向原执行线程发送信号。发送只需一次 write，不等待 Binder 或 D-Bus 回复；内核保存原线程身份，线程或进程退出后，旧 pipe 不会向复用同一 PID/TID 的新对象发送信号。

```mermaid
sequenceDiagram
    participant S as Sentry
    participant B as Binder
    participant E as executor 原生线程
    participant K as Linux
    S->>S: pipe2(O_NONBLOCK | O_CLOEXEC)
    S->>B: createThread(sysmsgId, pipe 读端)
    B->>E: 移交读端 FD
    E->>K: F_SETOWN_EX(F_OWNER_TID, 自己的 TID)
    E->>K: F_SETSIG(SIGCHLD) + O_ASYNC
    E-->>S: TID，已完成信号登记与 seccomp 安装
    S->>B: startThread(sysmsgId)
    S->>S: 原版 Context.Interrupt = 1，选择 ThreadID
    S->>K: write(该线程的 pipe 写端, 一个字节)
    K->>E: SIGCHLD
    E->>E: 清空 pipe，设置原有 pending 标记
```

## 端点与所有权

| 端点 | 建立时机与接收者 | 信号 | 释放 |
|---|---|---|---|
| 执行线程中断 | 每次 createThread 交付读端，由新 a64-exec 线程绑定自己 | SIGCHLD | 原生线程退出时释放读端；Sentry 地址空间回收时释放写端 |
| 强制终止 | attach 交付读端，由执行端绑定 executor 自身进程（F_OWNER_PID） | SIGKILL，终结整个 executor 进程 | 执行端对象回收时释放读端，stop 不提前关闭；Sentry 地址空间回收时释放写端 |

Sentry 创建 pipe，保留写端；本地 Kotlin 用 fromFd 复制读端，Binder 再复制到接收进程。ExecutorRole 用 detachFd 向 UniFFI 移交，Rust 在验证参数之前接收 OwnedFd 所有权。每一侧的临时副本在成功和失败路径均关闭。启动失败不发布 TID，不降级为数字 tgkill 或远程代发。地址空间最终退役关闭终止端点，再通过[原 Worker Binder 死亡确认](../workers/executor-pool.md#最终退役)完成回收；空闲借出/归还保留端点。

内核的 F_SETOWN_EX 保存 `struct pid` 引用，而非在发送时重新按数字查找目标。中断绑定发生在接收线程本身，终止端点绑定当前进程本身，不存在先取得 PID/TID、待对象退出后再绑定到新对象的窗口。终止端点的目标和 FD 均不跟随辅助线程退出，保证执行线程收尾卡住时仍可强制终止整个进程。Supervisor 继续管理启动身份和生命周期，不参与每次中断。

## 中断合并与错误

pipe 容量在交付前设为 4096 字节（内核按页面大小取整），交付后不调整。接收线程在登记时读取实际容量，一次性分配同容量缓冲区。SIGCHLD handler 仅执行一次覆盖容量的非阻塞 read（EINTR 重试），再执行已有的代码同步确认与 pending 标记；不分配内存、不增加辅助转发线程。内核 pipe 锁保证本次 read 排空已写入内容，后续 write 会再次通知。

SIGCHLD 会合并，因此每次收到它都排空 pipe，包括执行端自身发起的缓存同步或停止信号。是否向 guest 报告中断仍由原版 Context.Interrupt 决定。消息、寄存器、共享队列、futex、线程选择和映射顺序均保持上游。

写端 EAGAIN 表示 pipe 已满、已有待处理通知，按成功合并；EINTR 重试。读端关闭时写端 EPIPE 映射为上游 ESRCH；其他错误保留。写入成功表示提交通知，不承诺 guest 已处理。读端发生非预期错误时执行端终止，沿现有控制连接断开与死亡唤醒路径收尾。

关闭 SIGKILL pipe 的写端也会因 POLL_HUP 触发 SIGKILL，因此关闭该端点表示撤销整个执行端，只用于地址空间退役或失败路径。

同 UID 的信号权限不依赖 ptrace、dumpable 或父子关系。本方案选择 pipe 是为了绑定原内核身份和提供所有者消失时的终止联动；相较直接 tgkill，它增加 FD、缓冲区和 handler 排空操作，不将普通算法的性能结果作为信号成本对照。

Sentry 的读锁覆盖写入，关闭端点取得写锁，避免并发关闭后 FD 编号复用而误写其他文件。空闲 executor 保留全部端点，借出/归还不重建或重新绑定。执行端内部针对自己仍登记的线程使用原有 tgkill；登记生命周期锁和控制读者计数维持其退出同步。
