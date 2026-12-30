# 安全模型

[文档目录](../README.md) · [总体架构](overview.md) · [存储布局](storage-layout.md) · [术语表](../guide/glossary.md)

**全部 Employee 共用 App 的普通应用 UID，同 UID 进程共享文件、Binder 与应用权限。项目仅对 executor 的 `a64-exec-*` 执行线程安装轻量 seccomp 拒绝表，不提供进程内存、文件或 Binder 隔离；DBT 或 native 代码被攻破后，App 数据、其他 Employee 与其他容器均不受保护。**

seccomp 是限制宿主系统调用的 Linux 机制（见 [seccomp 文档](https://www.kernel.org/doc/html/latest/userspace-api/seccomp_filter.html)）；Android 原有[应用沙箱](https://source.android.com/docs/security/app-sandbox)策略保持不变。请仅在 Rosetta 中运行可信镜像。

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
| 进程属性与持久缓存 | 仅 Go 宿主角色（`SentryService`、`EngineService`）与 `:webui`（`WebUiService`）设 `PR_SET_DUMPABLE = 1` 读 `/proc/self/auxv`，其余 8 类非 Go Employee 默认不可转储（[原因](../subsystems/process/lifecycle.md#启动)）；`code_cache/shim/` 同 UID 共享，不构成跨容器安全凭证 |
| guest 访存 | 不做逐访存指针校验，不引入代理线程或 `SECCOMP_RET_USER_NOTIF` |

---

## 网络、静态密钥与扩展安全边界

| 边界面 | 信任边界 | 关键防护机制 |
|---|---|---|
| **容器网络与端口发布** | 流量以 App UID 普通 socket 发出，受 Android 联网/VPN/防火墙约束；网关不转发 `127/8` 与 `::1` | `runsc` 与 `daemon.json` 端口发布默认绑 `127.0.0.1`，见[容器网络](../subsystems/kernel/network.md) |
| **宿主原生 WebUI（`:webui`）** | 仅绑定随机回环端口 `127.0.0.1:0`，不支持外部浏览器；`e.Pre` 对一切路由（含 `/api/health`、静态资产）强校 256-bit `rosetta_gate` Cookie（缺/错均 fail-closed 返回 `403`）；仅内置单本地管理员（无外部登录、API Key 或多用户接口）；WebView gRPC 桥接仅对内置主帧开放 | 凭据经 AndroidKeyStore AES-256-GCM 加密存于 `files/webui-secrets.enc`（0600、排除备份、零明文临时文件）；App 内 WebView 经同 UID Binder `mintLocalSession()` 直签 Gate + 会话 Cookie（失效时经 `RefreshLocalSession` 重签），CORS/CSRF/WS 仅放行精确 `http://127.0.0.1:<port>`，`OpenExternalUrl` 仅放行 `http`/`https` |
| **虚拟 TPM 2.0** | 定位为静态密钥保护与标准 TPM 2.0 接口，而非同 UID 提权隔离 | 持久状态与 `checkpoint.img` 热快照均经 AndroidKeyStore AES-256-GCM 加密且排除云备份，见[虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| **硬件外设权限门禁** | 摄像头、麦克风、蓝牙与 USB 默认关闭，须显式声明 `dev.asl.*` 标签 | 摄像头/麦克风实时校验权限并租借 FGS（停流 0 ms 熄灯）；蓝牙 12+ `neverForLocation`；USB 零弹窗只读列举、读写逐设备弹窗授权并租借 `connectedDevice` FGS |
| **宿主加速推理** | 全局单例服务多容器，防范路径逃逸与篡改 `/dev/shm` 诱发宿主崩溃 | 每容器隔离 UDS 与模型仓；模型加载 `O_NOFOLLOW` + 私有暂存；`memfd` 施 `F_SEAL_SHRINK` + `MmapRaw` 防 `SIGBUS`/UB，见[宿主加速推理](../subsystems/inference/overview.md) |
| **宿主 CA 证书同步** | `dev.asl.ca-certs` 默认关闭；开启后以只读 `0444` 投影，guest uid 0 无法修改 | 统一读公开 `AndroidCAStore`；引擎写入 `0600` 快照并设不存在的 `SSL_CERT_DIR` 防回扫已停用系统 CA |
| **宿主机工具与 Docker API** | 能经 adb 连接者即可控制 `dockerd` 与全部容器，边界等同本机 `docker` 组 | `SO_PEERCRED` 与 `DevToolsProvider` 仅放行 App UID、`root(0)` 与 `shell(2000)`；每条 `adb reverse` gRPC 流校验一次性 `x-asl-token` |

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
| `process_vm_readv`（非本 PID） | 仅允许同 PID 冷取码；短读交取指故障处理 |
| `kill` / `tkill`；`tgkill`（非本进程） | 仅保留本进程线程间 `tgkill` 中断 |

架构不匹配调用一并拒绝；拒绝动作恒为 `EPERM`（不用 `USER_NOTIF`/`TRACE`/`SIGSYS`）。`open`/`ioctl`/`socket`/`mount` 不在拒绝表中，仍受 Android 原有策略约束；同 PID `process_vm_readv` 可读 ART 内存，不构成地址隔离。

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

- 每个执行线程自行安装（不用 `TSYNC` 扩散到 ART），线程复用时不叠加过滤；安装失败返回真实错误并回收实例，不伪装成性能降级。
- 优先使用 `SECCOMP_FILTER_FLAG_SPEC_ALLOW` 避免额外推测存储绕过开销；旧内核返回 `EINVAL`/`ENOSYS` 时回退 `prctl` 安装同一份 BPF。过滤器集中于 `shim` 的 `runtime::filter`。
- 过滤策略按性能测量决定：允许减弱或取消但须明确报告安全变化，且产品不设运行时回退。
