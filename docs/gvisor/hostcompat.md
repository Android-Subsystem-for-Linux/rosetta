# hostcompat:Android / Linux 宿主兼容

[文档目录](../README.md) · [gVisor 分支](fork.md) · [文件后端](../storage/filesystem/backend.md)

**gVisor 树内以 `pkg/hostcompat` 统一宿主兼容。上层调用同名 API，平台许可、内核能力和参数范围留在包内；Android 与 Linux 共用经过确认的回退实现。**

```mermaid
flowchart TB
    Caller["FileBackend / hostfd / hostmm / host VFS<br/>directfs 大小刷新与恢复"] --> Facade["pkg/hostcompat<br/>同名 API / 原参数及返回形式"]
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

需要保留 iovec 地址或 raw 调用形式的位置，使用同签名的 `Syscall`、`RawSyscall`、`Syscall6` 适配。它们只处理本页列出的兼容 syscall，其他调用原样转交；没有注册表、通用参数对象、动态 interface 分派或全进程拦截。

| 入口 / 原调用位置 | 集中处理 | 调用处的目标 diff |
|---|---|---|
| `Statx` / 树外 FileBackend | FD 属性兼容，转换真实 BasicStats；不伪造 btime | 根导入、属性刷新和路径重验证经既有 BackendFile 接缝调用；无后端分支保留原 unix.Statx |
| `Statx` / host、directfs 大小刷新与恢复 | 未经 FileBackend 的原 FD 属性调用兼容 | 仅保留这些独立调用处的前缀替换 |
| `Syscall6` / hostfd.iovecsReadWrite | `preadv2/pwritev2` 的零 flags 兼容；偏移为 -1 时用当前位置 I/O | 恢复 hostfd 原优化/转换逻辑，在既有 syscall 边界替换前缀；不复制 iovec 或新增缓冲 |
| `Syscall` / `RawSyscall` / hostmm | membarrier 许可判断；禁止查询时返回 ENOSYS，让原 Probe 得到能力不可用 | 保留上游 Probe、HostMemBarrier 和命令注册；替换底层调用前缀，删除外层 Android 判断 |

原 `hostsyscall` 的 raw 汇编与低栈职责保持上游。兼容包装不混入其 KVM/systrap 专用调用链；原调用区分 scheduler-aware 与 raw 的行为必须保留，raw 路径不做初始化、分配、日志或等待。

Go 包装使用 `//go:uintptrescapes` 保持指针实参到调用返回时仍存活，避免转成 `uintptr` 后丢失 GC 保活语义。现有 membarrier 的整数实参路径保持零分配；向量 I/O 沿用已有 iovec，不新增复制。

## 回退范围

| 功能 | 回退契约 | 保留边界 |
|---|---|---|
| statx | FD 属性请求用 descriptor-relative fstatat / AT_EMPTY_PATH，转换真实 BasicStats | 仅现有 FD/空路径参数范围；非法 flags/mask 保留错误，缺少 btime 不标记有效，不伪造字段 |
| membarrier | 平台禁止查询时返回 ENOSYS；原 hostmm.Probe 得到真实能力不可用，执行平台按原机制选同步方案 | 保留上游 HostMemBarrier、命令位与注册；Rust 自身代码同步可走控制信号，不让 Go syscall 包负责线程调度 |
| preadv2 / pwritev2 | 零 flags 可用 preadv / pwritev；offset=-1 用 readv / writev。Android 可直接选旧调用；Linux 原调用 ENOSYS 后回退 | 原 hostfd 单块快路径、iovec、偏移、短读写与 EOF 保留；非零 flags 不忽略、不伪造支持，平台禁止时不试调用 |

## 平台规则

| 条件 | 目标行为 |
|---|---|
| Android 平台禁止某 syscall | 调用前选兼容路径；无法兼容则返回不支持，不用 SIGSYS 试探 |
| Linux 或已允许调用的 Android | 使用原调用；收到 ENOSYS 才进入已确认的功能回退 |
| EPERM / EACCES、只读、参数错误、I/O 错误 | 保留 errno；不当作缺少功能，不通过换接口绕过权限 |
| 原生接口不支持某个参数组合 | 仅按明确契约回退；不忽略 flags，不返回虚假的成功 |
| 能力已确定 | 缓存稳定的平台许可与可安全缓存的探测结果；不在每次 I/O 读 SDK、uname 或 procfs |

Android 版本读取迁移现有已授权的启动 getter，留在 Android 私有文件；Linux 不出现 AndroidApiLevel 空实现。Android 与 Linux 用构建选择实现，不由上层传平台开关。`hostos.KernelVersion` 等上游信息工具按需复用；版本只提供线索，不能替代运行结果、厂商回移能力或平台许可。

同名 API 不等于宣称完整模拟所有新内核功能。Statx 的 FD/字段范围、向量 I/O 的零 flags 范围见[回退范围](#回退范围)。membarrier 仅返回真实可用能力，平台原有信号同步仍由执行平台提供。

```mermaid
flowchart LR
    Inside["hostcompat 私有实现<br/>平台文件 / 等价回退 / 错误转换"] --> Calls["业务调用处<br/>少量前缀替换"]
    Calls --> Upstream["保留上游已有<br/>能力对象 / I/O 优化 / 协议"]
```

Android 的已确认门禁：statx 从 API30 起允许尝试，membarrier 从 API29 起允许尝试。它们只判断平台调用许可，后续仍可能收到内核 ENOSYS。所有版本读取只在兼容包的 Android 私有实现启动缓存，Linux 无 AndroidApiLevel 空实现。

FD 属性的有效字段为 mode、nlink、uid/gid、ino、size、blocks/blksize、dev/rdev、atime/mtime/ctime。包装只返回真实宿主属性；树外 FileBackend 在实际文件操作层组合必要的 guest UID/GID 与链接计数，mode 仍来自宿主。兼容包不访问 DB。

## 文件后端边界

```mermaid
flowchart LR
    Product["Android 产品 / 挂载测试"] --> FileBackend["树外 FileBackend.Connection / BackendFile"]
    FileBackend --> Native["openat / 原 FD 操作"]
    FileBackend --> Stat["hostcompat.Statx"]
    Default["Linux 无后端默认路径"] --> Upstream["原 fsgofer / directfs 实现"]
    Upstream --> Original["原 unix.Statx / unix.Openat2"]
```

产品 Gofer 使用 FileBackend.Connection；复用 fsgofer 的 Config、ConnectionOpts 与 SupportedMessages 不会进入其文件操作实现。`runsc/fsgofer/lisafs.go` 保持上游，不在 hostcompat 中保留 Openat2 包装、平台开关或逐段遍历实现。Android 挂载测试使用产品后端；Linux 测试继续覆盖未注入后端的默认路径。

directfs 的根导入、属性刷新、路径重验证在后端存在时走 BackendFile；缺席时走上游原调用。O_APPEND 的最小 size 查询、checkpoint 恢复及 host 文件系统的 stdio/PTY 导入仍保留独立 Statx 兼容。无需为了撤掉这些前缀替换而新增后端 API，或让大小查询加载 DB 属性。

## 其他宿主差异

| 其他宿主差异 | 目标 |
|---|---|
| mmap_min_addr | SystemMMapMinAddr 的读取与 Android 不可读处理集中在 hostcompat；原 platform 类型/API 保留，Linux 原错误行为保留 |
| CPU / auxv | 复用上游 cpuid/hostos，Android 的 Linux ABI 接入不等同于 syscall 版本回退；不为测试更改 guest CPU 数量 |
| Rust seccomp 安装 | 原生边界内保留 seccomp SPEC_ALLOW → EINVAL/ENOSYS 时 prctl 安装同一策略；不经 Go/ART 转发 |
| 源码读取故障 | a64shim 保留仅同 PID 的 process_vm_readv 回退；不并入 Go 的版本框架 |
| TTY | [真实 PTY FD](../runtime/kernel-capabilities.md#真实-pty-fd) 使用原 host TTY 导入与 ioctl；暂不做降级，保留真实宿主错误，不修改 SELinux 或伪造 ioctl 结果 |
| memfd | 固定原生路径，创建失败报错；不恢复普通文件/ashmem 降级 |

不以 EPERM/EACCES、只读或 I/O 错误触发功能替代，不用 SIGSYS 模拟，不改 LISAFS/systrap 的协议与共享布局。

Android 门禁依据：[Android10 allowlist](https://android.googlesource.com/platform/bionic/+/android-10.0.0_r1/libc/SECCOMP_WHITELIST_COMMON.TXT)、[Android11 syscall 定义](https://android.googlesource.com/platform/bionic/+/android-11.0.0_r1/libc/SYSCALLS.TXT)。调用接入见本页“调用处”。
