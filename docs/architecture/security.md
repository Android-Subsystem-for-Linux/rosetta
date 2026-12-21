# 安全模型

[文档目录](../README.md) · [总体架构](overview.md) · [术语表](../guide/glossary.md)

**所有 Employee 共用 App 的普通应用 UID，同 UID 的进程共享文件、Binder 和应用权限。项目只给 executor 的 `a64-exec-*` 执行线程安装一张轻量 seccomp 拒绝表，它不提供文件、Binder 或进程内存隔离；DBT 或 native 代码被攻破后，App 数据、其他 Employee 和其他容器都不受保护。**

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
| 执行线程 | 安装新增过滤；guest SVC 仍由 DBT 交给 gVisor，guest 的 exec、fork、文件和网络功能不使用执行线程的同名宿主调用 |
| ART、Binder 与辅助线程 | 不安装新增过滤 |
| 进程属性 | Employee 进程可转储（[原因](../subsystems/process/lifecycle.md#启动)），同 UID 进程读取它的 `/proc/<PID>` 条目或 ptrace 它时只受 SELinux 限制 |
| 持久缓存 | 以普通应用 UID 读写；源码与编译条件只用于正确性匹配，不是容器之间的安全凭证 |
| guest 访存 | 不做逐访存指针校验，也不增加代理线程、内核通知或新的 syscall 虚拟化协议 |

---

## 网络、静态密钥与硬件隐私边界

| 边界面 | 机制与暴露范围 |
|---|---|
| **容器出网与端口发布** | guest 外网流量由 Sentry 以 App UID 普通 socket 发出，受 Android 联网权限、防火墙、VPN 与流量节省规则约束。`sandbox`/`bridge` 网关不转发 `127/8` 与 `::1`（可访问设备局域网）；`runsc` 发布端口默认监听 `127.0.0.1`；Docker Engine 默认监听 `0.0.0.0`/`[::]`，Rosetta App 启动后由 `DashboardStartupTasks` 自动向 `daemon.json` 写入 `"ip": "127.0.0.1"` 收敛至回环。详见[容器网络](../subsystems/kernel/network.md) |
| **内置 Arcane WebUI** | 仅监听 `127.0.0.1:3552`，需要管理员凭据认证，`framework/grpcjsb`（`AndroidWebViewGrpcJsbBridge`）仅对内置 WebView 本机同源主帧开放。管理员密码与加密密钥由 AndroidKeyStore 硬件 TEE 密钥（`asl.rosetta.arcane.secrets.v1`）经 `KeyStoreEnvelope` AES-256-GCM 静态加密存于 `files/arcane-secrets.enc`（不入备份）；启动 `rosetta-ui` 时经临时只读目录 `<dataDir>/run/arcane-secrets/` 配合 `ARCANE_*_FILE` 注入，`/api/health` 就绪后立即清除，避免明文落入 `docker inspect` |
| **容器虚拟 TPM 2.0** | 容器软件 TPM 持久状态（`tpm/{c,n}/<hex32>/`）与 `checkpoint.img` 热快照均由 AndroidKeyStore 硬件 TEE 密钥 AES-256-GCM 静态加密且不随备份导出；但因同应用 UID 进程均可访问同一应用的 KeyStore 别名，定位为静态密钥保护与标准 TPM 2.0 接口，而非同 UID 提权隔离边界，见[虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| **摄像头、麦克风与蓝牙隐私** | 三类硬件能力均需容器显式声明对应 `dev.asl.*` 标签并遵守 Android 运行期权限门禁：摄像头静态列举零开镜，仅 `STREAMON` 时实时校验 `CAMERA` 并租借 `camera` FGS，末路停流立即 `unbindAll()`（0 ms 熄灭绿点）；麦克风 `asl_input` 实时校验 `RECORD_AUDIO` 并租借 `microphone` FGS，停录 0 ms 关闭硬件流（不干涉 `asl_output.monitor`）；蓝牙在 Android 12+ 使用 `BLUETOOTH_SCAN` `neverForLocation` 不索取定位权限，未授权时降级返回受限态 |
| **宿主机工具与 Docker API** | Docker API [隧道](../subsystems/engine/overview.md#docker-api)按 `SO_PEERCRED`、`:boss` 的 `DevToolsProvider` 按 `Binder.getCallingUid()` 均仅放行 App UID、root（0）与 shell UID（2000），每条 `adb reverse` h2c gRPC 流要求一次性随机令牌 `x-asl-token` 鉴权。能用 adb 连接设备的人即可完全控制 dockerd 与所有容器，信任边界等同本机 Docker 的 `docker` 组 |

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

架构不匹配的调用被拒绝，拒绝动作是 `EPERM`，不用 `USER_NOTIF`、`TRACE`、`LOG` 或 `SIGSYS`；guest syscall 的结果不受影响。`open`、`ioctl`、`socket`、`mount` 等调用不在表中，仍只受 Android 原有策略约束，所以这不是完整的宿主沙箱。内存与 W^X、memfd 与已交付 FD、信号、futex、时钟、随机数和原生日志按原路径工作，不按地址、FD 或路径细分。同 PID 的 `process_vm_readv` 也能读到 ART 内存，不构成 guest 地址范围隔离。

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

- 每个执行线程自己安装，不用 `TSYNC` 扩散到 ART；线程复用时不叠加过滤。
- 安装失败返回真实错误并回收未就绪的实例，不当作性能降级静默继续。已安装的过滤不可撤销，策略调整只作用于新建的 Employee 或线程，语义见 [seccomp(2)](https://man7.org/linux/man-pages/man2/seccomp.2.html)。
- 安装使用 `SECCOMP_FILTER_FLAG_SPEC_ALLOW`，避免额外触发推测存储绕过缓解及其性能成本，不改变系统已有缓解。旧内核返回 `EINVAL`/`ENOSYS` 时用 `prctl` 安装同一份 BPF，这条路径没有 `SPEC_ALLOW`。
- 过滤器与 BPF 构造只在 shim 的 `runtime::filter`，结构与常量来自 `linux_raw_sys::ptrace` 与 `libc`（`prctl`、`sock_filter`、`sock_fprog`、`seccomp_data`）。

## 性能取舍

过滤策略按性能测量决定，可以减弱或取消，但必须明确报告安全下降，且不能改变 guest 结果或掩盖 baseline 回归。成本在基准对照中测量，覆盖热计算、futex 与迁移、冷翻译、源码故障和最慢用例；零 syscall 的热循环测不出过滤成本。产品策略没有运行时回退。
