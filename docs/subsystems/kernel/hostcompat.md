# hostcompat：Android / Linux 宿主兼容

[文档目录](../../README.md) · [gVisor 分支](../../development/forks.md#gvisor-补丁系列) · [decorfs](../decorfs/internals.md#原生-vfs-实现与-exclusive-缓存) · [术语表](../../guide/glossary.md)

> 对应代码：`3rdparty/gvisor/` · `framework/decorfs/`

**gVisor 树内用 `pkg/hostcompat` 统一处理宿主 syscall 的兼容。调用处只把包前缀换成 hostcompat，参数、结果和错误形式不变；平台许可、内核能力和参数范围的判断留在包内，Android 与 Linux 共用经过确认的回退实现。**

```mermaid
flowchart TB
    Caller["decorfs / hostfd / hostmm / host VFS"] --> Facade["pkg/hostcompat<br/>同名 API / 原参数及返回形式"]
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
unix.Statx(...) // → hostcompat.Statx(...)
```

需要保留 iovec 地址或 raw 调用形式的位置，使用同签名的 `Syscall`、`RawSyscall`、`Syscall6`。它们只处理本页列出的兼容 syscall，其他调用原样转交；没有注册表、通用参数对象、动态 interface 分派或全进程拦截。

| 入口 / 原调用位置 | 集中处理 | 调用边界 |
|---|---|---|
| `Statx` / 树外 `fsimpl/decorfs` | FD 与路径属性兼容，转换真实 BasicStats，不伪造 btime | `fsimpl/decorfs` VFS 适配层直接调用；零 gVisor 依赖的宿主存储引擎 `framework/decorfs` 在 `internal/statx` 内化同等 API 29 回退 |
| `Statx` / host VFS | stdio、PTY 等独立宿主 FD 的属性兼容 | 保留 host.go 调用处的前缀替换 |
| `Syscall6` / hostfd.iovecsReadWrite | `preadv2/pwritev2` 的零 flags 兼容；偏移为 -1 时用当前位置 I/O | 在既有 syscall 边界替换前缀，保留 hostfd 原优化；不复制 iovec 或新增缓冲 |
| `Syscall` / `RawSyscall` / hostmm | membarrier 许可判断；禁止查询时返回 ENOSYS，让原 Probe 得到能力不可用 | 保留上游 Probe、HostMemBarrier 和命令注册；只替换底层调用前缀 |

原 `hostsyscall` 的 raw 汇编与低栈职责保持上游，兼容包装不混入其 KVM/systrap 调用链。原调用区分 scheduler-aware 与 raw 的行为保留，raw 路径不做初始化、分配、日志或等待；Go 包装使用 `//go:uintptrescapes` 保证指针实参存活，membarrier 整数实参路径零分配。

## 回退范围

| 功能 | 回退契约 | 保留边界 |
|---|---|---|
| statx | 空路径（`AT_EMPTY_PATH`）与 `dirfd` 相对路径均用 `fstatat` 回退，转换真实 BasicStats | 非法 flags/mask 保留错误，缺少 btime 不标记有效 |
| membarrier | 平台禁止查询时返回 ENOSYS；原 hostmm.Probe 得到真实能力不可用，执行平台按原机制选同步方案 | 保留上游 HostMemBarrier、命令位与注册 |
| preadv2 / pwritev2 | 零 flags 用 preadv / pwritev；offset=-1 用 readv / writev。Android 直接选旧调用；Linux 原调用 ENOSYS 后回退 | 原 hostfd 单块快路径、iovec、偏移、短读写与 EOF 保留；非零 flags 不忽略、不伪造支持 |

FD 属性的有效字段为 mode、nlink、uid/gid、ino、size、blocks/blksize、dev/rdev、atime/mtime/ctime。包装只返回真实宿主属性，guest UID/GID 与链接计数由 decorfs 在文件操作层组合。

## 平台规则

| 条件 | 行为 |
|---|---|
| Android 平台禁止某 syscall | 调用前选兼容路径；无法兼容则返回不支持，不用 SIGSYS 试探 |
| Linux 或已允许调用的 Android | 使用原调用，收到 ENOSYS 才进入已确认的回退 |
| EPERM / EACCES、只读、参数错误、I/O 错误 | 保留 errno，不当作缺少功能，不换接口绕过权限 |
| 原生接口不支持某个参数组合 | 只按明确契约回退，不忽略 flags，不返回虚假的成功 |
| 能力已确定 | 缓存稳定的平台许可与可安全缓存的探测结果，不在每次 I/O 读 SDK、uname 或 procfs |

Android 平台门禁与缓存规则：

| syscall | Android 许可门禁 | 依据与边界 |
|---|---|---|
| `statx` | API 30+ 允许尝试 | [Android 11 syscall 定义](https://android.googlesource.com/platform/bionic/+/android-11.0.0_r1/libc/SYSCALLS.TXT)；仅判断平台许可，之后仍可能收到内核 `ENOSYS` |
| `membarrier` | API 29+ 允许尝试 | [Android 10 allowlist](https://android.googlesource.com/platform/bionic/+/android-10.0.0_r1/libc/SECCOMP_WHITELIST_COMMON.TXT)；同上，收到内核 `ENOSYS` 时回退 |

- **启动缓存与构建隔离**：设备 API 级别由已授权的启动 getter 读取并缓存，仅存在于 Android 私有实现（Linux 无空实现）。Android 与 Linux 通过构建选择实现，不由上层传入平台开关。
- **内核版本定位**：`hostos.KernelVersion` 等上游工具按需复用；内核版本仅作辅助线索，不替代运行结果、厂商回移能力或平台许可。

## decorfs 与上游默认路径

```mermaid
flowchart TB
    Product["Android 产品与挂载测试"] --> DecorFS["树外 fsimpl/decorfs VFS 适配层"]
    DecorFS --> HostStore["framework/decorfs<br/>（openat / 宿主 FD / internal/statx）"] & Stat["pkg/hostcompat（Statx 等）"]
    Host["host VFS / stdio / PTY"] --> Stat
    Default["上游 Gofer 包（保持零定制，非产品路径）"] --> Original["上游 unix.Statx / unix.Openat2"]
```

`fsimpl/decorfs` 通过中立宿主引擎 `framework/decorfs`（内化 API 29 `statx` 以保持零 gVisor 依赖）与 `pkg/hostcompat` 直接执行宿主 FD 操作，不使用 Connection、BackendFile 或 LISAFS。`runsc/fsgofer/lisafs.go` 与 `pkg/sentry/fsimpl/gofer` 保持上游，hostcompat 不提供 Openat2 包装；上游默认实现也不作为错误回退。

## 其他宿主差异

| 差异 | 行为 |
|---|---|
| mmap_min_addr | SystemMMapMinAddr 的读取、上游的页对齐与 Android 不可读处理集中在 hostcompat；原 platform 类型和 API 保留 |
| CPU / auxv | 复用上游 cpuid/hostos；不为测试更改 guest CPU 数量 |
| Rust seccomp 安装 | 原生边界内 SPEC_ALLOW 返回 EINVAL/ENOSYS 时用 prctl 安装同一策略，见[安全模型](../../architecture/security.md#安装) |
| 源码读取故障 | 执行端保留只限同 PID 的 process_vm_readv 回退 |
| TTY | [真实 PTY FD](capabilities.md#真实-pty-fd) 使用原 host TTY 导入与 ioctl；不做降级，保留真实宿主错误 |
| memfd | 固定原生路径，创建失败报错，见[内存文件与用量](capabilities.md#内存文件与用量) |

不以 EPERM/EACCES、只读或 I/O 错误触发功能替代，不用 SIGSYS 模拟，也不为 decorfs 新增宿主专用 RPC。
