# systrap 副本

[文档目录](../README.md) · [gVisor 分支](fork.md) · [DBT 执行模型](../dbt/execution.md)

Sentry 使用的 systrap 平台不是直接引用子模块里的包,而是 `core/pkg/sentry/platform/systrap` 下的一份 arm64 副本。保留副本是为了能在 hosted 接缝上定制,同时让其余部分逐字跟随上游:消息、寄存器布局、context queue、futex 序号、调度与快速路径控制器都是上游代码。

## 为什么需要接缝

上游 systrap 的 stub 是 Sentry 用 ptrace clone 出来的子进程。Android 上 guest 指令只能在 AMS 管理的 Worker 进程里执行,两者有六处结构差异,全部集中在 `stubhost_arm64.go`,上游文件里只留 `if s.host != nil` 分支:

| 差异 | 上游 stub | executor Worker |
|---|---|---|
| 出生 | clone 一个 stub 进程 | Supervisor 分配一个 executor;空闲实例留在本平台的池里,最多 4 个 |
| 线程 | ptrace 创建 sysmsg 线程 | 经 attachment 请求 executor 创建原生线程 |
| stub syscall | ptrace 注入 | 原 syscall 消息 + futex,由 executor 的 syscall 线程执行 |
| 映射 | 直接 mmap Sentry 的 FD | 文件 FD 先经 FilesUpdated 交付并确认,再提交原 mmap,见 [映射文件](../ipc/mapping-files.md) |
| 中断 | Sentry 直接 tgkill | 线程创建时交付绑定原身份的 pipe,写入触发内核 SIGCHLD;独立 pipe 触发 SIGKILL,见 [执行端信号](../ipc/executor-signals.md) |
| 存活与回收 | wait4 | 会话断开即判定死亡;Release 后先回收映射资源,再放回空闲池 |

此外有两处参数调整,同样只在 hosted 构造函数里:

- `deepSleepTimeout` 设为 200 µs(上游原生 stub 是 20 µs),覆盖 DBT 往返里多出的入口检查与现场交接,让上游的自适应轮询有时间命中。
- 关闭 syscall patching;地址空间上限取 executor 承诺的窗口容量。

## 审计

```sh
tools/systrap-sync.sh diff
```

把子模块当前提交的上游 systrap 目录(导入路径改写为副本的模块路径)与副本做 diff。正常情况下只看到:

- `stubhost_arm64.go` 整个文件;
- 上游文件里的 `s.host != nil` / `t.host != nil` 分支、`trackSharedRegion` 调用与 `hostSignal`;
- 导入行因 gofmt 排序产生的位置移动;
- 副本自带的 ABI 测试(`*_abi_test.go`、`sysmsg/abi_test.go`)与 `testutil`。

出现其他偏离就是越界修改,应当移回 a64shim 或接缝文件。sighandler 二进制(`sysmsg/sighandler.built-in.arm64.bin`)必须与上游逐字节一致。

## 升级

```sh
tools/systrap-sync.sh merge <旧合并点> <新合并点>
```

逐文件把上游 OLD→NEW 的变化三方合并进副本;冲突以标记形式留在文件里并以非零退出码报告,上游新增或删除的文件会单独列出。完整流程见 [gVisor 分支](fork.md#升级到新的-release)。

## 规则

- 消息、寄存器、Context、队列、futex 与映射顺序保持上游;不自建替代协议。
- bug 优先在 a64shim 里隔离修复;只有 executor 无法复刻的行为才进入接缝。
- 不新增内核通知、systrap 写入协调、共享字段或重置 RPC。DBT 的代码一致性由执行端自己承担,见 [源码一致性](../dbt/consistency.md)。
- 需要扩展 systrap 功能时,先确认能否在用户态(a64shim)实现;仍然必要的,先提出方案与依据,经同意再改。
- 附加 seccomp 只装在 `a64-exec-*` 线程上,不改上游 stub 的过滤与 SIGSYS 处理,见 [安全模型](../architecture/security.md)。
