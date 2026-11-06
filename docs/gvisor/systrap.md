# systrap 副本

[文档目录](../README.md) · [gVisor 分支](fork.md) · [Hosted 执行](../shim/hosted.md)

Sentry 使用的 systrap 平台不是直接引用子模块里的包,而是 `core/pkg/sentry/platform/systrap` 下的一份 arm64 副本。保留副本是为了能在 hosted 接缝上定制,同时让其余部分逐字跟随上游:消息、寄存器布局、context queue、futex 序号、调度与快速路径控制器都是上游代码。

## 为什么需要接缝

上游 systrap 的 stub 是 Sentry 用 ptrace clone 出来的子进程。Android 上 guest 指令只能在 AMS 管理的 Worker 进程里执行,两者有六处结构差异,全部集中在 `stubhost_arm64.go`,上游文件里只留 `if s.host != nil` 分支:

| 差异 | 上游 stub | executor Worker |
|---|---|---|
| 出生 | clone 一个 stub 进程 | Supervisor 按需分配一个 executor;空闲实例沿[available 策略](../workers/executor-pool.md)在本平台复用 |
| 线程 | ptrace 注入 clone 创建共享地址空间的任务，不设置 CLONE_THREAD；初始化后 detach | 经 attachment 请求 executor 创建同一 Worker 内的原生线程 |
| stub syscall | 初始化时 ptrace 注入；常规映射使用 syscall 线程的原共享消息与 futex | 共用原版 Go 消息填充、发送和返回值解析；执行端处理地址投影与 DBT 失效，Go 仅补充文件引用管理和死亡取消等待 |
| 映射 | 直接 mmap Sentry 的 FD | 文件 FD 先经 FilesUpdated 交付并确认,再提交原 mmap,见 [映射文件](../ipc/mapping-files.md) |
| 中断 | Sentry 直接 tgkill | 线程创建时交付绑定原身份的 pipe,写入触发内核 SIGCHLD;独立 pipe 触发 SIGKILL,见 [执行端信号](../ipc/executor-signals.md) |
| 存活与回收 | 父子关系与 wait4 | 会话断开取消执行等待；复用沿原引用计数；最终退役等待原 Worker Binder 死亡后才回收共享分配 |

此外 hosted 构造函数取 executor 承诺的窗口容量作为地址空间上限；ARM64 上游的 syscall patching 本身未实现，不额外设置禁用开关。执行端的队列等待沿用上游 `deepSleepTimeout`（20 µs），经 Bootstrap 交给执行端。

### 自适应的 Sentry 轮询时长

上游 Sentry 的快速路径分派器在没有 Context 回交时自旋，连续两次超过固定的 `deepSleepTimeout`（20 µs）就转入 futex 睡眠；之后 stub 回交时要先唤醒 Sentry。guest 两次 syscall 之间的计算一旦超过约 30 µs，每次 syscall 都要多付一次唤醒：真机 Hosted 绑两颗 A78 时多约 8 µs，允许全部 8 核时多 20–70 µs（唤醒可能落到小核或深度空闲的核上）。

副本用 `adaptive_spin.go` 代替这个固定值。每次 Context 回交时测两个量：Sentry 等了多久（stub 写入的 StateChangedTime 减去交出时刻），以及 Sentry 睡着时从 stub 发布到 Sentry 察觉的唤醒代价。分派器的超时取近期平均等待（1/8 权重的滑动平均），总自旋约为平均等待的两倍；只有当平均等待的两倍不超过唤醒代价的 16 倍（即省下的唤醒至少占等待的 1/16）时才延长，否则回到上游的 20 µs。等待很长的计算型负载因此不多耗 CPU。

| 两次 syscall 间的 guest 计算 | 上游固定值：每次多出（`c0` / `ff`） | 自适应：每次多出（`c0` / `ff`） |
|---|---:|---:|
| 0–16 µs | 1.8 µs / 1.8–2.3 µs | 1.9 µs / 1.8 µs |
| 32 µs | 9.7 µs / 23 µs | 2.0 µs / 2.0 µs |
| 64 µs | 9.8 µs / 37 µs | 3.5 µs / 5.7 µs |
| 128 µs | 11.7 µs / 50 µs | 11.6 µs / 10.7 µs |
| 256 µs | 12.2 µs / 74 µs | 12.3 µs / 22 µs |

条件：真机 951bc1ce0622，Hosted（release 执行器），静态 A64 程序每次 getpid 前做固定次数的依赖乘加，与同一程序原生运行的差值；源码见提交说明。代价是延长自旋期间 Sentry 占用一个核：64 µs 间隔时进程树 CPU 从 1.32 核升到 1.87 核，墙钟每次快 10.5%；1 ms 间隔时两者相同。上游按延迟统计开关快速路径的控制器（`metrics.go`）保持不变，CPU 不足时仍会关闭快速路径。

### 单核配置

可用 CPU 只有一个时，上游按 `NumCPU()==1` 永久关闭 Sentry 与 stub 两条快速路径，每次往返都经 futex 唤醒和同核调度切换。这是上游的单 CPU 选择；syscall 与整程序结论必须用多核配置，单核结果只作诊断并注明。

Hosted 的固定高位 stub 地址是独立投影的逻辑标签。初始化和归还地址空间时只清扫低位 guest 窗口；原生 stub 才清扫 `stubEnd` 到原生用户地址上限的区域。两者不能混算，否则在原生地址上限低于 stub 标签的设备上会发生长度下溢。消息、映射顺序与原生 stub 的清扫行为保持原样。

## ptrace 与 hosted 接缝

非父子进程关系不禁止 ptrace。同 UID 进程满足 dumpable、SELinux 和设备内核权限检查时可以 attach；非 debug executor 可自行设置 `PR_SET_DUMPABLE`，不要求把 APK 改成 debuggable。[Linux 权限检查](https://man7.org/linux/man-pages/man2/ptrace.2.html)

hosted 接缝保留的依据是执行模型。上游 clone 的 sysmsg 任务有独立 TGID、共享文件表和精简地址空间；executor 线程与 ART、Binder、Rust 运行时共处一个 AMS 进程。原版初始化直接设置宿主寄存器、信号栈和过滤，并通过 SIGSTOP 协调任务；DBT 则须保留宿主 TLS/栈，以逻辑地址恢复 guest 现场。ptrace 的寄存器与 syscall 注入能力不能自动提供这些适配，也不会在 detach 后保留 Sentry 与 Worker 的真实父子关系。

Go 的 syscall 消息发送与返回值解析只有原版一套实现。hosted 只在外围维护已确认映射对应的 FD 引用，并在等待时观察 executor 死亡。死亡路径同时设置 dead、改变请求序号并唤醒 futex，覆盖死亡发生在检查与 FUTEX_WAIT 之间的窗口；共享消息、回复序号及映射顺序不变。

`dead` 表示此 subprocess 已不可继续执行，不代表控制连接断开时所有原生线程已经停止。共享页复用必须经过[最终退役](../workers/executor-pool.md#最终退役)的原 Binder 死亡确认；不使用临时 ptrace 关系或控制连接 EOF 替代它。

## 审计

```sh
tools/systrap-sync.sh diff
```

把子模块当前提交的上游 systrap 目录(导入路径改写为副本的模块路径)与副本做 diff。正常情况下只看到:

- `stubhost_arm64.go` 与 `adaptive_spin.go` 整个文件;
- 分派器读取 `spin.timeout()`、`waitOnState` 记录一次等待与唤醒代价、`initSleepTimeouts` 重置估计;
- 上游文件里的 `s.host != nil` / `t.host != nil` 分支、`trackSharedRegion` 调用与 `hostSignal`，以及 syscall 线程的 hosted 死亡取消等待;
- 导入行因 gofmt 排序产生的位置移动;
- 副本自带的 ABI、上下文和 hosted syscall 测试，以及 `testutil`。

出现其他偏离就是越界修改,应当移回执行端或接缝文件。sighandler 二进制(`sysmsg/sighandler.built-in.arm64.bin`)必须与上游逐字节一致。

## 升级

```sh
tools/systrap-sync.sh merge <旧合并点> <新合并点>
```

逐文件把上游 OLD→NEW 的变化三方合并进副本;冲突以标记形式留在文件里并以非零退出码报告,上游新增或删除的文件会单独列出。完整流程见 [gVisor 分支](fork.md#升级到新的-release)。

## 规则

- 消息、寄存器、Context、队列、futex 与映射顺序保持上游;不自建替代协议。
- bug 优先在执行端里隔离修复;只有 executor 无法复刻的行为才进入接缝。
- 不新增内核通知、systrap 写入协调、共享字段或重置 RPC。DBT 的代码一致性与 executor 复用前的清理由执行端自己承担（shim 见[源码一致性](../shim/hosted.md#源码一致性)）；清理不完整时 executor 直接退役。
- 需要扩展 systrap 功能时,先确认能否在用户态(执行端)实现;仍然必要的,先提出方案与依据,经同意再改。
- 附加 seccomp 只装在 `a64-exec-*` 线程上,不改上游 stub 的过滤与 SIGSYS 处理,见 [安全模型](../architecture/security.md)。
