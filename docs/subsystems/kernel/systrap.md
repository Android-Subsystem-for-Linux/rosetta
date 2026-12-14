# systrap 副本

[文档目录](../../README.md) · [gVisor 分支](../../development/forks.md#gvisor-补丁系列) · [Hosted 执行](../execution/hosted.md) · [术语表](../../guide/glossary.md)

**Sentry 使用的 systrap 平台是 `runtime/core/sentry/pkg/sentry/platform/systrap` 下的一份 arm64 副本，不直接引用子模块里的包。保留副本是为了在 hosted 接缝上定制，其余部分逐字跟随上游：消息、寄存器布局、context queue、futex 序号、调度与快速路径控制器都是上游代码。**

systrap 用共享内存交接 guest 现场，Android 进程模型的差异由外围适配补齐。

```mermaid
flowchart TB
    S["Sentry 上游 systrap 调度逻辑"]
    E["executor Worker 中的 shim"]
    T["a64-exec-* 原生执行线程"]
    S <-->|"共享 Context · 队列 · futex"| E
    S <-->|"IExecutor / IExecutorObserver NDK Binder：引导、映射 FD 与控制"| E
    E --> T
```

## 为什么需要接缝

上游 systrap 的 stub 是 Sentry 用 ptrace clone 出来的子进程。Android 上 guest 指令只能在 AMS 管理的 Worker 进程里执行，两者有六处结构差异，集中在 `stubhost_arm64.go`（进程名同步位于 `stubhost_name_arm64.go`），上游文件里只留 `if s.host != nil` 分支：

| 差异 | 上游 stub | executor Worker |
|---|---|---|
| 出生 | clone 一个 stub 进程 | Supervisor 按需分配一个 executor；空闲实例沿 [available 策略](../workers/lifecycle.md#空闲-executor-复用池)在本平台复用 |
| 线程 | ptrace 注入 clone 创建共享地址空间的任务，不设置 CLONE_THREAD；初始化后 detach | 经 attachment 请求 executor 创建同一 Worker 内的原生线程 |
| stub syscall | 初始化时 ptrace 注入；常规映射使用 syscall 线程的原共享消息与 futex | 共用原版 Go 消息填充、发送和返回值解析；执行端处理地址投影与 DBT 失效，Go 只补充文件引用管理和死亡取消等待 |
| 映射 | 直接 mmap Sentry 的 FD | 文件 FD 先经 FilesUpdated 交付并确认，再提交原 mmap，见[映射文件](../ipc/executor-channel.md#映射文件协议与闲置缓存) |
| 中断 | Sentry 直接 tgkill | 线程创建时交付绑定原身份的 pipe，写入触发内核 SIGCHLD；独立 pipe 触发 SIGKILL，见[执行端信号](../ipc/executor-channel.md#执行端信号-pipe) |
| 存活与回收 | 父子关系与 wait4 | 会话断开取消执行等待；复用沿原引用计数；最终退役等原 Worker Binder 死亡后才回收共享分配 |

此外，hosted 构造函数取 executor 承诺的窗口容量作为地址空间上限；ARM64 上游没有实现 syscall patching，不额外设置禁用开关。执行端的队列等待沿用上游 `deepSleepTimeout`（20 µs），经 Bootstrap 交给执行端。

Hosted 的固定高位 stub 地址是独立投影的逻辑标签。初始化和归还地址空间时只清扫低位 guest 窗口；原生 stub 才清扫 `stubEnd` 到原生用户地址上限的区域。两者不能混算，否则在原生地址上限低于 stub 标签的设备上会发生长度下溢。

### 为什么不用 ptrace

非父子进程关系不禁止 ptrace。同 UID 进程满足 dumpable、SELinux 和设备内核权限检查时可以 attach，非 debug executor 可以自行设置 `PR_SET_DUMPABLE`，见 [ptrace(2)](https://man7.org/linux/man-pages/man2/ptrace.2.html)。

保留 hosted 接缝的依据是执行模型。上游 clone 的 sysmsg 任务有独立 TGID、共享文件表和精简地址空间；executor 线程与 ART、Binder、Rust 运行时共处一个 AMS 进程。原版初始化直接设置宿主寄存器、信号栈和过滤，并用 SIGSTOP 协调任务；DBT 则必须保留宿主 TLS 和栈，以逻辑地址恢复 guest 现场。ptrace 的寄存器与 syscall 注入能力不提供这些适配，detach 后也不保留 Sentry 与 Worker 的父子关系。

### 死亡观察

Go 的 syscall 消息发送与返回值解析只有原版一套实现。hosted 只在外围维护已确认映射对应的 FD 引用，并在等待时观察 executor 死亡。死亡路径同时设置 dead、改变请求序号并唤醒 futex，覆盖死亡发生在检查与 FUTEX_WAIT 之间的窗口。

`dead` 表示这个 subprocess 不能继续执行，不代表所有原生线程已经停止。共享页复用必须经过[空闲 executor 复用池](../workers/lifecycle.md#空闲-executor-复用池)中的原 Binder 死亡确认，不用临时 ptrace 关系或控制连接 EOF 代替。

## 进程名称同步

gVisor 的可选 ProcessNameObserver 只发布 task 生命周期和 leader comm 变化。hosted subprocess 在所属 Sentry 内选择代表 ThreadGroup，复用原回收协程通过 [`IExecutor.setProcessName`](../ipc/executor-channel.md#setprocessname) 异步交付给 shim。空闲时采用 swapper。此诊断机制不修改共享现场、Context Switch 或 syscall 热路径。

## 自适应的 Sentry 轮询时长

上游 Sentry 的快速路径分派器在没有 Context 回交时自旋，连续两次超过固定的 `deepSleepTimeout`（20 µs）就转入 futex 睡眠，之后 stub 回交时要先唤醒 Sentry。自旋占用 CPU，睡眠增加唤醒开销，合适的时长取决于实际负载与调度。

副本用 `adaptive_spin.go` 代替这个固定值。每次 Context 回交时测两个量：Sentry 等了多久（stub 写入的 StateChangedTime 减去交出时刻），以及 Sentry 睡着时从 stub 发布到 Sentry 察觉的唤醒代价。分派器的超时取近期平均等待（1/8 权重的滑动平均），总自旋约为平均等待的两倍；只有平均等待的两倍不超过唤醒代价的 16 倍（即省下的唤醒至少占等待的 1/16）时才延长，否则回到上游的 20 µs。等待很长的计算型负载因此不多耗 CPU。

上游按延迟统计开关快速路径的控制器（`metrics.go`）保持不变，CPU 不足时仍会关闭快速路径。当前产物的 syscall 性能覆盖见[测量缺口](../../results/shim.md#覆盖缺口)。

### 单核配置

可用 CPU 只有一个时，上游按 `NumCPU()==1` 永久关闭 Sentry 与 stub 两条快速路径，每次往返都经 futex 唤醒和同核调度切换。syscall 与整程序结论必须用多核配置，单核结果只作诊断并注明。

## 审计

```sh
bazel run --config=local //tools/systrap-sync -- diff
```

把子模块当前提交的上游 systrap 目录（导入路径改写为副本的模块路径）与副本做 diff。正常情况下只看到：

- `stubhost_arm64.go`、`stubhost_name_arm64.go` 与 `adaptive_spin.go` 整个文件；
- 分派器读取 `spin.timeout()` 并在目标 Context 已就绪时直接进入下一轮交接、跳过末尾 `yield()`；`waitOnState` 记录一次等待与唤醒代价；`initSleepTimeouts` 重置估计；
- 上游文件里的 `s.host != nil` / `t.host != nil` 分支、`trackSharedRegion` 调用与 `hostSignal`，以及 syscall 线程的 hosted 死亡取消等待；
- 导入行因 gofmt 排序产生的位置移动；
- `stubfilter_precompiled.go`：go 分支只按 amd64 生成预编译过滤器（字节码检查 `AUDIT_ARCH_X86_64`），副本改为首次使用时用同一 `stubfilter` 程序在 arm64 上预编译一次；
- 副本自带的上下文和 hosted syscall 测试，以及 `testutil`。

出现其他偏离就是越界修改，应当移回执行端或接缝文件。sighandler 二进制（`sysmsg/sighandler.built-in.arm64.bin`）必须与上游逐字节一致。

## 升级

```sh
bazel run --config=local //tools/systrap-sync -- merge <旧合并点> <新合并点>
```

逐文件把上游 OLD→NEW 的变化三方合并进副本：副本未改动的文件直接取上游新版本；两侧都改动的文本文件经 `git merge-file` 合并，冲突以标记形式留在文件里并以非零退出码报告；两侧都改动的二进制文件、上游新增或删除的文件单独列出，由人工处理。完整流程见 [gVisor 升级](../../development/forks.md#升级-gvisor)。

## 规则

- 消息、寄存器、Context、队列、futex 与映射顺序保持上游，不自建替代协议。
- bug 优先在执行端里隔离修复；只有 executor 无法复刻的行为才进入接缝。
- 不新增内核通知、systrap 写入协调、共享字段或重置 RPC。DBT 的代码一致性与 executor 复用前的清理由执行端承担，见[源码一致性](../execution/cache-and-coherence.md#源码一致性)；清理不完整时 executor 直接退役。
- 需要扩展 systrap 功能时，先确认能否在用户态（执行端）实现；仍然必要的，先提出方案与依据，经同意再改。
- 附加 seccomp 只装在 `a64-exec-*` 线程上，不改上游 stub 的过滤与 SIGSYS 处理，见[安全模型](../../architecture/security.md)。
