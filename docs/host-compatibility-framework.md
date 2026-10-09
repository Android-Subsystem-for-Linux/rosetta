# 宿主兼容框架

[目标入口](target-review.md) · [兼容语义](host-compatibility.md) · [openat2](openat2-compatibility-review.md)

**gVisor 树内以 `pkg/hostcompat` 统一宿主兼容。上层调用同名 API，平台许可、内核能力和参数范围留在包内；Android 与 Linux 共用经过确认的回退实现。按本稿实施并验收。**

```mermaid
flowchart TB
    Caller["fsgofer / hostfd / hostmm / host VFS"] --> Facade["pkg/hostcompat<br/>同名 API / 原参数及返回形式"]
    Facade --> Android["Android：启动缓存的平台许可"]
    Facade --> Linux["Linux：保留原生调用入口"]
    Android -->|"禁止试调用"| Fallback["私有兼容实现"]
    Android -->|"允许"| Original["原宿主 syscall"]
    Linux --> Original
    Original -->|"成功 / 普通错误"| Reply["原结果 / errno"]
    Original -->|"明确不支持"| Match{"当前参数可等价回退？"}
    Match -->|"是"| Fallback
    Match -->|"否"| Reply
    Fallback --> Reply
```

## 调用处

```go
// 参数、结果类型和错误处理保持原样，只替换调用前缀。
unix.Statx(...)   // → hostcompat.Statx(...)
unix.Openat2(...) // → hostcompat.Openat2(...)
```

需要保留 iovec 地址或 raw 调用形式的位置，使用同签名的 `Syscall`、`RawSyscall`、`Syscall6` 适配。它们只处理本稿列出的兼容 syscall，其他调用原样转交；没有注册表、通用参数对象、动态 interface 分派或全进程拦截。

| 入口 / 原调用位置 | 集中处理 | 调用处的目标 diff |
|---|---|---|
| `Statx` / fsgofer、host、directfs | FD 属性兼容，转换真实 BasicStats；不伪造 btime | 原参数与返回类型，替换包前缀 |
| `Openat2` / fsgofer.getParentFD | 原调用或限定参数的逐段 FD 遍历 | 替换一个调用前缀；原三个使用者不变 |
| `Syscall6` / hostfd.iovecsReadWrite | `preadv2/pwritev2` 的零 flags 兼容；偏移为 -1 时用当前位置 I/O | 恢复 hostfd 原优化/转换逻辑，在既有 syscall 边界替换前缀；不复制 iovec 或新增缓冲 |
| `Syscall` / `RawSyscall` / hostmm | membarrier 许可判断；禁止查询时返回 ENOSYS，让原 Probe 得到能力不可用 | 保留上游 Probe、HostMemBarrier 和命令注册；替换底层调用前缀，删除外层 Android 判断 |

原 `hostsyscall` 的 raw 汇编与低栈职责保持上游。兼容包装不混入其 KVM/systrap 专用调用链；原调用区分 scheduler-aware 与 raw 的行为必须保留，raw 路径不做初始化、分配、日志或等待。

Go 包装使用 `//go:uintptrescapes` 保持指针实参到调用返回时仍存活，避免转成 `uintptr` 后丢失 GC 保活语义。现有 membarrier 的整数实参路径保持零分配；向量 I/O 沿用已有 iovec，不新增复制。

## 平台规则

| 条件 | 目标行为 |
|---|---|
| Android 平台禁止某 syscall | 调用前选兼容路径；无法兼容则返回不支持，不用 SIGSYS 试探 |
| Linux 或已允许调用的 Android | 使用原调用；收到 ENOSYS 才进入已确认的功能回退 |
| EPERM / EACCES、只读、参数错误、I/O 错误 | 保留 errno；不当作缺少功能，不通过换接口绕过权限 |
| 原生接口不支持某个参数组合 | 仅按明确契约回退；不忽略 flags，不返回虚假的成功 |
| 能力已确定 | 缓存稳定的平台许可与可安全缓存的探测结果；不在每次 I/O 读 SDK、uname 或 procfs |

Android 版本读取迁移现有已授权的启动 getter，留在 Android 私有文件；Linux 不出现 AndroidApiLevel 空实现。Android 与 Linux 用构建选择实现，不由上层传平台开关。`hostos.KernelVersion` 等上游信息工具按需复用；版本只提供线索，不能替代运行结果、厂商回移能力或平台许可。

同名 API 不等于宣称完整模拟所有新内核功能。Statx 的 FD/字段范围、Openat2 的 resolve/flags 范围、向量 I/O 的零 flags 范围见[语义契约](host-compatibility.md)。membarrier 仅返回真实可用能力，平台原有信号同步仍由执行平台提供。

```mermaid
flowchart LR
    Inside["hostcompat 私有实现<br/>平台文件 / 等价回退 / 错误转换"] --> Calls["业务调用处<br/>少量前缀替换"]
    Calls --> Upstream["保留上游已有<br/>能力对象 / I/O 优化 / 协议"]
```

## 修改与清理

| 位置 | 目标 |
|---|---|
| `pkg/hostcompat` | 唯一 syscall 兼容实现；函数按原调用保持类型，私有 helper 只服务对应实现 |
| `pkg/hostsyscall/statx*` | 兼容实现与测试迁入 hostcompat，不保留重复包装或旧入口适配 |
| `pkg/hostos/syscall_*` | Android 许可/getter 迁入 hostcompat；hostos 保留原通用宿主信息职责 |
| `pkg/sentry/hostfd` | 删除 Android 专用分支，恢复原单块快路径、短读写与 EOF 处理；保留必要 syscall 接入 |
| `pkg/sentry/hostmm` | 删除外层许可门禁；保留原 Probe/HostMemBarrier，不另建能力框架 |
| `platform.SystemMMapMinAddr` | 宿主读取与 Android 不可读处理集中为 hostcompat 同名入口；原 platform getter/类型只转交，Linux 原错误行为保留 |
| CPU/auxv | 沿用上游 cpuid 与 hostos；Android 的 Linux ABI 接入不混为 syscall 版本回退，不改 guest CPU 数量 |
| Rust 执行端 | seccomp 安装与自身 membarrier 回退留在 a64shim 的原生边界；不为复用 Go 包引入 FFI/ART 往返 |

不扩大为整个 unix 包的复制品，不包装无兼容需求的 syscall；不迁移 binfmt/xattr 业务扩展，不改 LISAFS/systrap，不恢复内存降级、探测进程或 assets 宿主副本。

实施顺序：统一入口与平台文件 → 迁移已实现兼容并删除分散分支 → 接入 openat2 → Android/Linux 定点与参数/错误/FD 测试 → raw 路径及热 I/O 成本检查 → qualityCheck → 独立提交 gVisor 接入 → 最终产物与 baseline。Linux 侧以允许的 ARM64 环境验证，不引入未授权 x64 或 Docker 执行。
