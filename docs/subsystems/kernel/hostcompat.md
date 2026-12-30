# hostcompat：Android / Linux 宿主兼容

[文档目录](../../README.md) · [子模块补丁](../../development/forks.md) · [decorfs 内部实现](../decorfs/internals.md#原生-vfs-实现与-exclusive-缓存) · [内核装配](capabilities.md) · [术语表](../../guide/glossary.md)

> 对应代码：`3rdparty/gvisor/` · `framework/foundation/go/statx/` · `framework/decorfs/`

**Android 沙箱里的 seccomp 规则比标准 Linux 更严格，直接调用被禁的系统调用会立刻触发 `SIGSYS` 杀掉进程。为此，gVisor 树内用 `pkg/hostcompat` 集中封装了 Android 与 Linux 的宿主系统调用差异：业务调用点只需改一下包名前缀，参数、返回类型和错误形式都保持不变。** 平台 API 许可判断、内核能力探测与等价兼容回退统一收口在这个包内；凡是当前 Android 版本禁止的系统调用，在真正发起前就会直接走兼容路径，绝不靠触发 `SIGSYS` 去试探。

```mermaid
flowchart TB
    Caller["fsimpl/decorfs · hostfd · hostmm · host VFS"] --> Facade["pkg/hostcompat（同名 API · 原签名）"]
    Facade --> Android["Android：启动期缓存平台 API 许可"]
    Facade --> Linux["Linux：直走原生 syscall"]
    Android -->|"平台禁止调用"| Fallback["包内等价回退实现"]
    Android -->|"平台允许"| Original["原宿主 syscall"]
    Linux --> Original
    Original -->|"成功或普通错误"| Reply["原样返回结果或 errno"]
    Original -->|"内核 ENOSYS"| Match{"参数可等价回退？"}
    Match -->|"是"| Fallback
    Match -->|"否"| Reply
    Fallback --> Reply
```

---

## 覆盖范围与调用边界

`pkg/hostcompat` 只覆盖下表列出的几个兼容入口，其余系统调用全部原样透传，不设全局注册表、动态分发或全进程拦截。原 `hostsyscall` 的底层汇编（raw）和低栈调用职责继续沿用上游实现，raw 路径不做初始化、内存分配、打日志或等待。Go 包装函数使用 `//go:uintptrescapes` 保障指针存活，只传整数参数的 `membarrier` 路径全程零分配。

| 入口 / 调用点 | 兼容与回退契约 | 保留边界 |
|---|---|---|
| `Statx`（`host` VFS；主仓 `decorfs` 链路走 `framework/foundation/go/statx`） | Android API 30+ 才允许尝试 `statx`；更低版本或遇内核 `ENOSYS` 时自动改用 `fstatat`（支持 `AT_EMPTY_PATH` 与 `dirfd` 相对路径）并转换为真实 `BasicStats` | 非法 flags 或 mask 原样保留错误，不伪造 `btime`。不依赖 gVisor 的主仓存储与 VFS 适配层统一经 `framework/foundation/go/statx` 提供同等的 API 29 回退 |
| `Syscall6`（`hostfd.iovecsReadWrite`） | `preadv2` / `pwritev2` 在 flags 为 0 时自动退回 `preadv` / `pwritev`（`offset = -1` 时改用 `readv` / `writev`）；Android 直接选旧调用，Linux 遇 `ENOSYS` 才回退 | 保留 `hostfd` 单块快路径与 iovec、短读写和 EOF 语义；传入非零 flags 时不会忽略，也不会伪造支持 |
| `Syscall` / `RawSyscall`（`hostmm`） | Android API 29+ 允许尝试 `membarrier`，被平台禁止时直接返回 `ENOSYS`，让上游 `hostmm.Probe` 真实识别到该能力不可用 | 保留上游 `Probe`、`HostMemBarrier` 与命令注册 |
| `SystemMMapMinAddr` | 集中处理 `/proc/sys/vm/mmap_min_addr` 的读取、页对齐，以及 Android 无法读取时的回退逻辑 | 保留原有 platform 类型与 API |

---

## 平台门禁与错误不变量

| 规则 | 契约 |
|---|---|
| 平台门禁来源 | `statx` 依据 Android 11 Bionic 定义（API 30+ 允许尝试）；`membarrier` 依据 Android 10 allowlist（API 29+ 允许尝试）。设备 API 级别只在启动时读取并缓存一次，Android 与 Linux 通过构建标签在编译期隔离，不会在每次 I/O 时查 SDK、`uname` 或 procfs |
| 错误严格透传 | `EPERM`、`EACCES`、只读、非法参数与真实 I/O 错误一律原样返回，不会当成能力缺失去换接口绕过权限检查 |
| 不改上游 Gofer 路径 | 产品文件挂载统一走 `fsimpl/decorfs` + `framework/decorfs` + `pkg/hostcompat`；上游 `fsimpl/gofer` 与 `runsc/fsgofer/lisafs.go` 保持零定制，不提供 `Openat2` 包装，也不额外做错误回退 |

```mermaid
flowchart TB
    Product["Android 产品与挂载测试"] --> DecorFS["树外 fsimpl/decorfs VFS 适配层"]
    DecorFS --> HostStore["framework/decorfs（openat · 宿主 FD）"] & FoundationStat["framework/foundation/go/statx（主仓统一 Statx 回退）"]
    Host["host VFS · stdio · PTY"] --> Stat["pkg/hostcompat（gVisor 树内 Statx 等）"]
    Default["上游 Gofer（保持上游零定制，非产品路径）"] --> Original["上游 unix.Statx · unix.Openat2"]
```

其他宿主能力边界归属对应专题：TTY 不降级与 `memfd` 见[内核装配与内存](capabilities.md)，执行线程轻量 seccomp 见[安全模型](../../architecture/security.md)，执行端源码取码回退见[缓存与代码一致性](../execution/cache-and-coherence.md)。
