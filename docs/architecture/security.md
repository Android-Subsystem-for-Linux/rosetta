# 安全模型

[文档目录](../README.md) · [总体架构](overview.md) · [术语表](../guide/glossary.md)

**所有 Employee 共用 App 的普通应用 UID，同 UID 进程共享文件、Binder 和应用权限。项目仅对 executor 的 `a64-exec-*` 执行线程安装轻量 seccomp 拒绝表，不提供文件、Binder 或进程内存隔离；DBT 或 native 代码被攻破后，App 数据、其他 Employee 和其他容器都不受保护。**

seccomp 是限制宿主系统调用的 Linux 机制，见 [seccomp 边界](https://www.kernel.org/doc/html/latest/userspace-api/seccomp_filter.html)。Android 原有的[应用沙箱](https://source.android.com/docs/security/app-sandbox)策略保持不变。

```mermaid
flowchart TB
    subgraph W["executor Employee"]
        ART["ART / Binder"]
        Helper["缓存 / syscall 辅助线程"]
        Guest["guest 翻译代码"] --> Exec["a64-exec-*"]
        Exec --> Filter["轻量 seccomp"]
    end
    Filter --> Host["Android 宿主 syscall"]
    Exec --> Queue["asl 协议区"] --> S["gVisor guest syscall"]
```

| 范围 | 规则 |
|---|---|
| 执行线程 | 安装轻量拒绝表；guest SVC 由 DBT 交 gVisor 处理，exec、fork、文件与网络不走执行线程的同名宿主调用 |
| ART、Binder 与辅助线程 | 不安装新增过滤 |
| 进程属性 | Employee 进程可转储（[原因](../subsystems/process/lifecycle.md#启动)），同 UID 进程读取其 `/proc/<PID>` 或 ptrace 只受 SELinux 约束 |
| 持久缓存 | 以普通应用 UID 读写；源码与编译条件仅用于正确性匹配，不构成跨容器安全凭证 |
| guest 访存 | 不做逐访存指针校验，不增加代理线程、内核通知或新的 syscall 虚拟化协议 |

---

## 网络、静态密钥与扩展安全边界

| 边界面 | 信任与暴露边界 | 关键防护机制 |
|---|---|---|
| **容器网络与端口发布** | guest 流量以 App UID 普通 socket 发出，受 Android 联网权限、VPN 与防火墙约束；`sandbox`/`bridge` 网关可访局域网、不转发 `127/8` 与 `::1` | `runsc` 端口发布默认绑 `127.0.0.1`；App 启动自动向 `daemon.json` 写入 `"ip": "127.0.0.1"` 收敛 Docker 发布端口，见[容器网络](../subsystems/kernel/network.md) |
| **宿主原生 WebUI（`:webui`）** | 默认仅监听 `127.0.0.1:3552`（冲突回落 `127.0.0.1:0`），同时信任 `127.0.0.1:<port>` 与 `localhost:<port>`（保障 `adb forward`）并维持外部浏览器本地会话鉴权；WebView 同源 gRPC 桥接仅对内置 WebView 本机主帧开放 | 凭据经 AndroidKeyStore 硬件 TEE 密钥 AES-256-GCM 静态加密存于 `files/webui-secrets.enc`（仅 `:webui` 读写、零明文临时 `_FILE`、排除备份）；App 内 WebView 经同 UID Binder `mintLocalSession()` 免密直签会话 |
| **容器虚拟 TPM 2.0** | 定位为静态密钥保护与标准 TPM 2.0 接口，而非同 UID 提权隔离边界 | 持久状态与 `checkpoint.img` 热快照均经 AndroidKeyStore AES-256-GCM 加密且排除云备份，见[虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| **摄像头、麦克风、蓝牙与 USB** | 四类外设均需容器显式声明 `dev.asl.*` 标签并遵守 Android 权限门禁 | 摄像头零开镜列举、`STREAMON` 校验 `CAMERA` 并租借 FGS、停流 0 ms 熄灭绿点；麦克风实时校验 `RECORD_AUDIO` 并租借 FGS；蓝牙 12+ `neverForLocation`；USB 零弹窗只读列举、首次读写经 `UsbManager.requestPermission` 逐设备弹窗授权并租借 `connectedDevice` FGS |
| **加速推理（`InferenceService`）** | 全局共享宿主单例同时服务多容器，需防止不可信模型路径逃逸及客体篡改 `/dev/shm` 诱发宿主崩溃 | 每容器隔离 UDS 与模型仓；模型加载 `O_NOFOLLOW` 并拷贝私有暂存；`memfd` 施 `F_SEAL_SHRINK` + `MmapRaw` 防 `SIGBUS`/UB，布尔输入先拷后验，见[宿主加速推理](../subsystems/inference/overview.md) |
| **宿主 CA 证书同步** | 容器 `dev.asl.ca-certs` 默认关闭；开启后以只读 `0444` 投影宿主信任库，guest uid 0 亦无法修改 | 引擎与 Sentry 均通过公开 `AndroidCAStore` 读取信任库；引擎启动期将快照写入 `0600` 文件并设不存在的 `SSL_CERT_DIR`，避免回扫 `/system/etc/security/cacerts` 重新纳入已停用的系统 CA |
| **宿主机工具与 Docker API** | 能经 adb 连接设备者即可完全控制 `dockerd` 与全部容器，信任边界等同本机 `docker` 组 | 隧道 `SO_PEERCRED` 与 `DevToolsProvider` 均仅放行 App UID、root（0）与 shell（2000）；每条 `adb reverse` gRPC 流校验一次性 `x-asl-token` |

---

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
| `execve` / `execveat` | executor 不执行宿主程序；guest exec 由 Sentry 实现 |
| `clone` / `clone3`（AArch64 上 fork/vfork 均经由 clone） | 执行线程不创建宿主进程或线程；线程由未加新过滤的管理线程创建 |
| `ptrace` / `process_vm_writev` | DBT 不需要这些宿主操控能力 |
| `process_vm_readv` 的其他目标 PID | 只允许同 PID 的冷取码；读取失败或短读交给取指故障处理 |
| `kill` / `tkill`；`tgkill` 的其他目标进程 | 保留本进程线程间的 `tgkill` 中断，不控制其他宿主进程 |

架构不匹配的调用被拒绝，拒绝动作为 `EPERM`，不使用 `USER_NOTIF`、`TRACE`、`LOG` 或 `SIGSYS`；guest syscall 结果不受影响。`open`、`ioctl`、`socket`、`mount` 等调用不在拒绝表中，仍受 Android 原有策略约束，因此这不是完整的宿主沙箱。内存与 W^X、memfd 与已交付 FD、信号、futex、时钟、随机数和原生日志按原路径工作；同 PID 的 `process_vm_readv` 也能读到 ART 内存，不构成 guest 地址范围隔离。

---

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
    M-->>S: createThread 返回 TID，执行线程进入调度循环
```

- 每个执行线程自行安装，不用 `TSYNC` 扩散到 ART；线程复用时不叠加过滤。
- 安装失败返回真实错误并回收未就绪实例，不作为性能降级静默继续。已安装的过滤不可撤销，策略调整只作用于新建的 Employee 或线程，语义见 [seccomp(2)](https://man7.org/linux/man-pages/man2/seccomp.2.html)。
- 安装优先使用 `SECCOMP_FILTER_FLAG_SPEC_ALLOW`，避免额外触发推测存储绕过缓解及其性能成本；旧内核返回 `EINVAL`/`ENOSYS` 时改用 `prctl` 安装同一份 BPF（不含 `SPEC_ALLOW`）。
- 过滤器与 BPF 构造集中于 `shim` 的 `runtime::filter`，结构与常量来自 `linux_raw_sys::ptrace` 与 `libc`。

## 性能取舍

过滤策略按性能测量决定，可以减弱或取消，但必须明确报告安全下降，且不能改变 guest 结果或掩盖 baseline 回归。成本在基准对照中测量，覆盖热计算、futex 与迁移、冷翻译、源码故障和最慢用例；零 syscall 的热循环测不出过滤成本。产品策略不设运行时回退。
