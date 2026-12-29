# hostcompat：Android / Linux 宿主兼容

[文档目录](../../README.md) · [子模块补丁](../../development/forks.md) · [decorfs 内部实现](../decorfs/internals.md#原生-vfs-实现与-exclusive-缓存) · [内核装配](capabilities.md) · [术语表](../../guide/glossary.md)

> 对应代码：`3rdparty/gvisor/` · `framework/decorfs/`

**gVisor 树内使用 `pkg/hostcompat` 集中封装 Android / Linux 宿主系统调用差异，调用点仅替换包前缀而不改参数、返回类型或错误形式。** 平台许可门禁、内核能力探测与已确认的参数等价回退统一收口在包内，Android 禁止的系统调用在调用前直接走兼容路径，绝不触发 `SIGSYS` 试探。

```mermaid
flowchart TB
    Caller["fsimpl/decorfs · hostfd · hostmm · host VFS"] --> Facade["pkg/hostcompat（同名 API · 原签名）"]
    Facade --> Android["Android：启动期缓存平台 API 许可"]
    Facade --> Linux["Linux：直走原生 syscall"]
    Android -->|"平台禁止试调"| Fallback["私有等价回退实现"]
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

`pkg/hostcompat` 仅覆盖下表列出的兼容入口，其余调用原样透传，不设注册表、动态分发或全进程拦截。原 `hostsyscall` 的 raw 汇编与低栈职责保持上游，raw 路径不做初始化、分配、日志或等待；Go 包装使用 `//go:uintptrescapes` 保障指针存活，`membarrier` 整数实参路径零分配。

| 入口 / 调用点 | 兼容与回退契约 | 保留边界 |
|---|---|---|
| `Statx`（树外 `fsimpl/decorfs` 与 `host` VFS） | Android API 30+ 允许试调，否则或遇内核 `ENOSYS` 回退 `fstatat`（覆盖 `AT_EMPTY_PATH` 与 `dirfd` 相对路径）并转换真实 `BasicStats` | 非法 flags/mask 保留错误，不伪造 `btime`；零 gVisor 依赖的宿主存储引擎 `framework/decorfs` 在 `internal/statx` 内化同等 API 29 回退 |
| `Syscall6`（`hostfd.iovecsReadWrite`） | `preadv2`/`pwritev2` 零 flags 回退 `preadv`/`pwritev`（`offset = -1` 用 `readv`/`writev`）；Android 直接选旧调用，Linux 遇 `ENOSYS` 回退 | 保留 `hostfd` 单块快路径与 iovec/短读写/EOF 语义；非零 flags 不忽略、不伪造支持 |
| `Syscall` / `RawSyscall`（`hostmm`） | Android API 29+ 允许试调 `membarrier`，平台禁止时返回 `ENOSYS`，使上游 `hostmm.Probe` 真实识别能力不可用 | 保留上游 `Probe`、`HostMemBarrier` 与命令注册 |
| `SystemMMapMinAddr` | 集中处理 `/proc/sys/vm/mmap_min_addr` 读取、页对齐与 Android 不可读回退 | 保留原 platform 类型与 API |

---

## 平台门禁与错误不变量

| 规则 | 契约 |
|---|---|
| 平台门禁来源 | `statx` 依据 Android 11 Bionic 定义（API 30+ 允许尝试）；`membarrier` 依据 Android 10 allowlist（API 29+ 允许尝试）。设备 API 级别在启动期读取缓存一次，Android 与 Linux 经构建标签隔离，不在每次 I/O 查 SDK/`uname`/procfs |
| 错误严格透传 | `EPERM`/`EACCES`、只读、非法参数与真实 I/O 错误一律原样返回，不视为能力缺失，不换接口绕过权限 |
| 无上游默认回退 | 产品文件挂载统一走 `fsimpl/decorfs` + `framework/decorfs` + `pkg/hostcompat`；上游 `fsimpl/gofer` 与 `runsc/fsgofer/lisafs.go` 保持零定制，不提供 `Openat2` 包装，也不作错误回退 |

```mermaid
flowchart TB
    Product["Android 产品与挂载测试"] --> DecorFS["树外 fsimpl/decorfs VFS 适配层"]
    DecorFS --> HostStore["framework/decorfs（openat · 宿主 FD · internal/statx）"] & Stat["pkg/hostcompat（Statx 等）"]
    Host["host VFS · stdio · PTY"] --> Stat
    Default["上游 Gofer（保持上游零定制，非产品路径）"] --> Original["上游 unix.Statx · unix.Openat2"]
```

其他宿主能力边界归属对应专题：TTY 无降级与 `memfd` 见[内核装配与内存](capabilities.md)，执行线程轻量 seccomp 见[安全模型](../../architecture/security.md)，执行端源码取码回退见[缓存与代码一致性](../execution/cache-and-coherence.md)。
