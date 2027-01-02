# 安全模型

[文档目录](../README.md) · [总体架构](overview.md) · [存储布局](storage-layout.md) · [术语表](../guide/glossary.md)

**所有 Employee 进程共用同一个普通 Android 应用 UID，同 UID 下的进程共享文件、Binder 通道和应用权限。本项目只对 `executor` 中的 `a64-exec-*` 执行线程安装了轻量 seccomp 拒绝表，不提供进程内存、文件或 Binder 级别的强隔离；一旦翻译器或原生代码被攻破，App 自身数据、其他 Employee 和其他容器都不会受到保护。**

seccomp 是 Linux 用来限制进程系统调用的机制（见 [seccomp 文档](https://www.kernel.org/doc/html/latest/userspace-api/seccomp_filter.html)）；Android 系统原有的[应用沙箱](https://source.android.com/docs/security/app-sandbox)边界保持不变。因此请只在 Rosetta 中运行可信镜像。

```mermaid
flowchart TB
    subgraph W["executor Employee（同 App UID）"]
        ART["ART / Binder（无新增过滤）"]
        Helper["缓存 / syscall 辅助线程（无新增过滤）"]
        Guest["guest 翻译代码"] --> Exec["a64-exec-*"]
        Exec --> Filter["轻量 seccomp 拒绝表"]
    end
    Filter --> Host["Android 宿主 syscall"]
    Exec --> Queue["platform/asl 协议区"] --> S["gVisor guest syscall"]
```

| 范围 | 规则 |
|---|---|
| 执行线程（`a64-exec-*`） | 安装轻量拒绝表；guest SVC 由 DBT 交 Sentry 处理 |
| ART / Binder / 辅助线程 | 不安装新增过滤 |
| 进程属性与持久缓存 | 只有基于 Go 运行时的宿主 Employee（`SentryService`、`EngineService`）以及 `:webui`（`WebUiService`）会设置 `PR_SET_DUMPABLE = 1` 以便读取 `/proc/self/auxv`，其余 8 类非 Go 的 Employee 默认保持不可转储（[原因](../subsystems/process/lifecycle.md#启动)）；`code_cache/shim/` 在同 UID 下共享，不能当作跨容器安全凭证 |
| guest 访存 | 不对每次访存做指针合法性校验，也不引入代理线程或 `SECCOMP_RET_USER_NOTIF` |

---

## 网络、静态密钥与扩展安全边界

| 边界面 | 信任边界 | 关键防护机制 |
|---|---|---|
| **容器网络与端口发布** | 流量以普通 App UID 的 socket 发出，受 Android 联网权限、VPN 和防火墙约束；虚拟网关不转发 `127/8` 和 `::1` 回环流量 | `runsc` 与 `daemon.json` 端口发布默认只绑定 `127.0.0.1`，见[容器网络](../subsystems/kernel/network.md) |
| **宿主原生 WebUI（`:webui`）** | 只监听本机随机回环端口 `127.0.0.1:0`，不支持外部浏览器访问。`e.Pre` 中间件对所有路由（含 `/api/health` 与静态资源）严格校验 256-bit `rosetta_gate` Cookie，缺失或错误一律默认拒绝（fail-closed）返回 `403`。内置唯一本地管理员，不提供外部登录、API Key 或多用户接口；WebView gRPC 桥接也只对内置主帧开放 | 凭据用 AndroidKeyStore AES-256-GCM 加密保存在 `files/webui-secrets.enc`（权限 `0600`、排除云备份、全程不写明文临时文件）。App 内 WebView 通过同 UID Binder 调用 `mintLocalSession()` 直接签发 Gate 和会话 Cookie（失效时通过 `RefreshLocalSession` 重签）；CORS/CSRF/WS 仅放行精确的 `http://127.0.0.1:<port>`，`OpenExternalUrl` 仅放行 `http`/`https` |
| **虚拟 TPM 2.0** | 定位是保护静态密钥并提供标准 TPM 2.0 接口，而不是解决同 UID 下的提权隔离 | 持久状态与 `checkpoint.img` 运行中快照均通过 AndroidKeyStore AES-256-GCM 加密并排除云备份，见[虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| **硬件外设权限门禁** | 摄像头、麦克风、蓝牙和 USB 默认全部关闭，必须显式声明 `dev.asl.*` 标签才会开启 | 摄像头与麦克风实时校验权限并申请 FGS 租约，停止采集后 0 ms 立即熄灭系统绿点；蓝牙在 Android 12+ 声明 `neverForLocation`；USB 查看设备列表时不弹授权框，读写时逐设备弹窗授权并申请 `connectedDevice` FGS |
| **宿主加速推理** | 全局单例服务同时面向多个容器，重点防范路径穿越和恶意篡改 `/dev/shm` 诱发宿主崩溃 | 每个容器隔离 UDS 与模型仓目录；加载模型时加 `O_NOFOLLOW` 并先写入私有暂存区；对 `memfd` 加上 `F_SEAL_SHRINK` 密封并配合 `MmapRaw`，防止恶意截断触发 `SIGBUS` 或未定义行为（UB），见[宿主加速推理](../subsystems/inference/overview.md) |
| **宿主 CA 证书同步** | `dev.asl.ca-certs` 默认关闭；开启后以只读权限 `0444` 投影进容器，即使容器内的 root（uid 0）也无法修改 | 统一读取公开的 `AndroidCAStore`；引擎写入 `0600` 快照，并把 `SSL_CERT_DIR` 设为不存在的路径，防止工具回扫已停用的系统 CA |
| **宿主机工具与 Docker API** | 能通过 `adb` 连上手机就能控制 `dockerd` 和所有容器，权限边界等同于本机 `docker` 用户组 | `SO_PEERCRED` 与 `DevToolsProvider` 只放行当前 App UID、`root(0)` 和 `shell(2000)`；每条 `adb reverse` gRPC 流校验一次性 `x-asl-token`；Docker 隧道的每条 `CONNECT` 流由设备端 Go 强制端到端 mTLS（临时 CA + 客户端证书），防止宿主机多用户环境下未授权进程接入本机回环 TCP 端口 |

---

## 拒绝表

```mermaid
flowchart TB
    Call["执行线程触发宿主 syscall"] --> Arch["核对 AArch64 架构"]
    Arch --> Fast["futex 等高频必要调用直接 ALLOW"]
    Fast --> Rules["检查少量危险调用拒绝表与目标 PID"]
    Rules --> Result["命中返回 EPERM · 其余 ALLOW"]
```

| 拒绝调用 | 理由 |
|---|---|
| `execve` / `execveat` | executor 不执行宿主程序；guest exec 由 Sentry 实现 |
| `clone` / `clone3` | 执行线程不创建宿主进程或线程；线程由未加过滤的管理线程创建 |
| `ptrace` / `process_vm_writev` | DBT 不需要宿主操控能力 |
| `process_vm_readv`（跨 PID 调用） | 只允许读取本进程（同 PID）内存做冷取码；发生短读时交给取指故障路径处理 |
| `kill` / `tkill`；`tgkill`（跨进程调用） | 只保留向本进程内其他线程发送 `tgkill` 中断的能力 |

非 AArch64 架构的系统调用一并拒绝；命中拒绝表时统一返回 `EPERM`（不用 `USER_NOTIF`、`TRACE` 或 `SIGSYS`）。`open`、`ioctl`、`socket`、`mount` 不在拒绝表中，仍受 Android 原有策略约束；同 PID 的 `process_vm_readv` 可以读取 ART 内存，因此不构成地址空间隔离。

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
    E-->>M: 策略安装成功后再发布可启动 TID
    M-->>S: createThread 返回 TID，进入调度循环
```

- 每个执行线程各自独立安装过滤规则（不使用 `TSYNC`，避免波及 ART 线程），线程被复用时也不会重复叠加过滤表；安装失败会直接返回真实错误并回收该实例，绝不假装成功或悄悄降级。
- 优先带 `SECCOMP_FILTER_FLAG_SPEC_ALLOW` 标志安装，避免触发额外的推测存储绕过开销；如果旧内核返回 `EINVAL` 或 `ENOSYS`，再退回 `prctl` 安装同一份 BPF 规则。过滤规则集中维护在 `shim` 的 `runtime::filter`。
- 过滤策略的取舍以真实性能测量为准：如需减弱或取消某条规则，必须明确报告安全影响，但产品本身不设运行时自动放宽的回退开关。
