# 安全模型

[文档目录](../README.md) · [总体架构](overview.md) · [术语表](../guide/glossary.md)

**所有 Worker 共用 App 的普通应用 UID，同 UID 的进程共享文件、Binder 和应用权限。项目只给 executor 的 `a64-exec-*` 执行线程安装一张轻量 seccomp 拒绝表，它不提供文件、Binder 或进程内存隔离；DBT 或 native 代码被攻破后，App 数据、其他 Worker 和其他容器都不受保护。**

seccomp 是限制宿主系统调用的 Linux 机制，见 [seccomp 边界](https://www.kernel.org/doc/html/latest/userspace-api/seccomp_filter.html)。Android 原有的[应用沙箱](https://source.android.com/docs/security/app-sandbox)策略保持不变。

```mermaid
flowchart TB
    subgraph W["executor Worker"]
        ART["ART / Binder"]
        Helper["pressure / 缓存 / syscall 辅助线程"]
        Guest["guest 翻译代码"] --> Exec["a64-exec-*"]
        Exec --> Filter["轻量 seccomp"]
    end
    Filter --> Host["Android 宿主 syscall"]
    Exec --> Queue["原 systrap"] --> S["gVisor guest syscall"]
```

| 范围 | 规则 |
|---|---|
| 执行线程 | 安装新增过滤；guest SVC 仍由 DBT 交给 gVisor，guest 的 exec、fork、文件和网络功能不使用执行线程的同名宿主调用 |
| ART、Binder 与辅助线程 | 不安装新增过滤 |
| 进程属性 | Worker 进程可转储（[原因](../subsystems/workers/lifecycle.md#启动)），同 UID 进程读取它的 `/proc/<PID>` 条目或 ptrace 它时只受 SELinux 限制 |
| 持久缓存 | 以普通应用 UID 读写；源码与编译条件只用于正确性匹配，不是容器之间的安全凭证 |
| guest 访存 | 不做逐访存指针校验，也不增加代理线程、内核通知或新的 syscall 虚拟化协议 |

## 网络

guest 的外网流量由 Sentry 以 App UID 的普通 socket 发出，Android 对本 App 的联网权限、按应用的防火墙、VPN 与流量节省规则同样作用于容器。网关不转发到 `127/8` 与 `::1`，guest 访问不到只监听 Android 回环地址的服务，但能访问设备局域网地址上的服务。发布端口缺省监听 Android 的 `127.0.0.1`，设备上的任何 App 都能连接；监听 `0.0.0.0` 会暴露到局域网。机制见[容器网络](../subsystems/kernel/network.md)。

Docker API 的[隧道](../subsystems/engine/overview.md#docker-api)按 SO_PEERCRED 只接受 App UID、root 与 shell UID，能用 adb 连接设备的人就能完全控制 dockerd 与所有容器，与本机 Docker 的 docker 组相同。

## 拒绝表

```mermaid
flowchart TB
    Call["执行线程触发宿主 syscall"] --> Arch["核对 AArch64 架构"]
    Arch --> Fast["futex 等高频必要调用直接 ALLOW"]
    Fast --> Rules["检查少量危险调用拒绝表与目标 PID"]
    Rules --> Result["命中拒绝返回 EPERM · 其余 ALLOW"]
```

| 拒绝调用 | 理由 |
|---|---|
| execve / execveat | executor 不执行宿主程序；guest exec 由 Sentry 实现 |
| clone / clone3（及相应 ABI 的 fork/vfork） | 执行线程不创建宿主进程或线程；线程由未加新过滤的管理线程创建 |
| ptrace / process_vm_writev | DBT 不需要这些宿主操控能力 |
| process_vm_readv 的其他目标 PID | 只允许同 PID 的冷取码；读取失败或短读交给取指故障处理 |
| kill / tkill；tgkill 的其他目标进程 | 保留本进程线程间的 tgkill 中断，不控制其他宿主进程 |

架构不匹配的调用被拒绝，拒绝动作是 EPERM，不用 USER_NOTIF、TRACE、LOG 或 SIGSYS；guest syscall 的结果不受影响。open、ioctl、socket、mount 等调用不在表中，仍只受 Android 原有策略约束，所以这不是完整的宿主沙箱。内存与 W^X、memfd 与已交付 FD、信号、futex、时钟、随机数和原生日志按原路径工作，不按地址、FD 或路径细分。同 PID 的 process_vm_readv 也能读到 ART 内存，不构成 guest 地址范围隔离。

## 安装

```mermaid
sequenceDiagram
    participant M as 管理线程
    participant E as 新 a64-exec 线程
    participant S as sentry
    M->>E: 创建原生线程
    E->>E: TLS / 优先级 / altstack / 信号登记
    E->>E: NO_NEW_PRIVS + SECCOMP
    E-->>M: 策略安装成功，再返回可启动 TID
    M-->>S: createThread 原结果
    S->>M: 原共享栈 / Msg 初始化，再 startThread
    M->>E: 打开原执行闸
```

- 每个执行线程自己安装，不用 TSYNC 扩散到 ART；线程复用时不叠加过滤。上游 stub 的过滤与 systrap ABI 不改。
- 安装失败返回真实错误并回收未就绪的实例，不当作性能降级静默继续。已安装的过滤不可撤销，策略调整只作用于新建的 Worker 或线程，语义见 [seccomp(2)](https://man7.org/linux/man-pages/man2/seccomp.2.html)。
- 安装使用 `SECCOMP_FILTER_FLAG_SPEC_ALLOW`，避免额外触发推测存储绕过缓解及其性能成本，不改变系统已有缓解。旧内核返回 EINVAL/ENOSYS 时用 prctl 安装同一份 BPF，这条路径没有 SPEC_ALLOW。
- 过滤器与 BPF 构造只在 shim 的 `runtime::filter`，结构与常量来自 `linux_raw_sys::ptrace` 与 `libc`（`prctl`、`sock_filter`、`sock_fprog`、`seccomp_data`）。

## 性能取舍

过滤策略按性能测量决定，可以减弱或取消，但必须明确报告安全下降，且不能改变 guest 结果或掩盖 baseline 回归。成本在基准对照中测量，覆盖热计算、futex 与迁移、冷翻译、源码故障和最慢用例；零 syscall 的热循环测不出过滤成本。产品策略没有运行时回退。
