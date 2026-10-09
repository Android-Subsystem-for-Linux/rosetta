# 宿主兼容语义

[统一框架](host-compatibility-framework.md) · [目标入口](target-review.md) · [openat2](openat2-compatibility-review.md)

**gVisor 树内 hostcompat 对 Android/Linux 提供同名调用。这里只定义功能、错误和回退范围；平台选择与调用许可由框架包内部处理。按统一框架实施，完成后统一运行最终验收。**

```mermaid
flowchart LR
    Call["原 API 名称 / 参数"] --> Compat["hostcompat"]
    Compat -->|"可调用"| Native["原宿主接口"]
    Native -->|"ENOSYS / 已确认不支持"| Equivalent["当前参数的等价回退"]
    Compat -->|"平台禁止调用"| Equivalent
    Native -->|"其他结果"| Result["原结果 / errno"]
    Equivalent --> Result
```

| 功能 | 回退契约 | 保留边界 |
|---|---|---|
| statx | FD 属性请求用 descriptor-relative fstatat / AT_EMPTY_PATH，转换真实 BasicStats | 仅现有 FD/空路径参数范围；非法 flags/mask 保留错误，缺少 btime 不标记有效，不伪造字段 |
| membarrier | 平台禁止查询时返回 ENOSYS；原 hostmm.Probe 得到真实能力不可用，执行平台按原机制选同步方案 | 保留上游 HostMemBarrier、命令位与注册；Rust 自身代码同步可走控制信号，不让 Go syscall 包负责线程调度 |
| preadv2 / pwritev2 | 零 flags 可用 preadv / pwritev；offset=-1 用 readv / writev。Android 可直接选旧调用；Linux 原调用 ENOSYS 后回退 | 原 hostfd 单块快路径、iovec、偏移、短读写与 EOF 保留；非零 flags 不忽略、不伪造支持，平台禁止时不试调用 |
| openat2 | 原生调用或原参数子集的逐段 FD 遍历；Android 许可不足直接走旧调用，Linux ENOSYS 时共用回退 | 只兼容当前 Gofer 的 O_PATH/O_NOFOLLOW/O_CLOEXEC、mode=0、RESOLVE_NO_SYMLINKS；不模拟其他 resolve 功能，保留末段符号链接本身 FD 的语义 |

Android 的已确认门禁：statx 从 API30 起允许尝试，membarrier 从 API29 起允许尝试。它们只判断平台调用许可，后续仍可能收到内核 ENOSYS。Openat2 不设置未经源码确认的 SDK 阈值。所有版本读取只在兼容包的 Android 私有实现启动缓存，Linux 无 AndroidApiLevel 空实现。

FD 属性的有效字段为 mode、nlink、uid/gid、ino、size、blocks/blksize、dev/rdev、atime/mtime/ctime。host、fsgofer、directfs 与大小刷新复用同一 Statx 包装。返回真实宿主属性；Sentry 的可选树外 DB 扩展在 VFS 侧组合 guest UID/mode 等元数据，不能将宿主兼容包装改成虚拟属性来源。

```mermaid
flowchart LR
    Host["hostcompat.Statx<br/>真实宿主属性"] --> VFS["Sentry VFS"]
    DB[("可选 guest 元数据 DB")] --> VFS
    VFS --> Guest["guest 属性 / 权限语义"]
```

| 其他宿主差异 | 目标 |
|---|---|
| mmap_min_addr | SystemMMapMinAddr 的读取与 Android 不可读处理集中在 hostcompat；原 platform 类型/API 保留，Linux 原错误行为保留 |
| CPU / auxv | 复用上游 cpuid/hostos，Android 的 Linux ABI 接入不等同于 syscall 版本回退；不为测试更改 guest CPU 数量 |
| Rust seccomp 安装 | 原生边界内保留 seccomp SPEC_ALLOW → EINVAL/ENOSYS 时 prctl 安装同一策略；不经 Go/ART 转发 |
| 源码读取故障 | a64shim 保留仅同 PID 的 process_vm_readv 回退；不并入 Go 的版本框架 |
| TTY | 暂不做降级，保留真实宿主错误，不修改 SELinux 或伪造 ioctl 结果 |
| memfd | 固定原生路径，创建失败报错；不恢复普通文件/ashmem 降级 |

不以 EPERM/EACCES、只读或 I/O 错误触发功能替代，不用 SIGSYS 模拟，不改 LISAFS/systrap 的协议与共享布局。

Android 门禁依据：[Android10 allowlist](https://android.googlesource.com/platform/bionic/+/android-10.0.0_r1/libc/SECCOMP_WHITELIST_COMMON.TXT)、[Android11 syscall 定义](https://android.googlesource.com/platform/bionic/+/android-11.0.0_r1/libc/SYSCALLS.TXT)。具体调用接入、清理和验证顺序见[统一框架](host-compatibility-framework.md)。
