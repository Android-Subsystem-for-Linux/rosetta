# 容器引擎与管理界面方案

方案日期 2026年11月21日 · 状态：待评审，尚未实施

## 结论

**容器引擎运行在 Android 宿主侧，Rosetta 作为它的 OCI 运行时，每个容器有自己的 Sentry。引擎以库的方式嵌入 containerd 2.x，自写运行时插件、基于 decorfs 的 snapshotter 和 Docker Engine API；界面 fork Arcane 的 SvelteKit 前端，在 App 的 WebView 里运行。**

这套结构对应 Kata Containers 和 gVisor 接入 containerd 的标准部署：引擎在宿主上，沙箱按容器划分。Docker CLI、docker compose 和 Arcane 后端都只是 Docker API 的客户端，可以原样使用。外网访问和发布端口由每个 Sentry 自带的 [NAT 网关](../runtime/network.md)提供，engine 只补容器之间的二层互通。

## 1 现状与缺口

| 层 | 负责什么 | 业界实现 | Rosetta 现状 |
|---|---|---|---|
| 管理界面 | 列表、日志、终端、设置 | Docker Desktop、Podman Desktop、Arcane | `app/` 里的 busybox 演示控制台 |
| 引擎 API | 给界面和 CLI 的统一接口 | Docker Engine API | 无 |
| 引擎 | 拉取和存储镜像、解包分层、写时复制、从镜像配置生成 OCI spec、网络、卷、日志 | dockerd + containerd | 无。App 手写 `OciSpec`，从 assets 复制 busybox |
| OCI 运行时 | 按 bundle 启动一个容器 | runc、runsc | 已有：`ISupervisor` / `IContainer`，Mac 上的 runsc |
| 内核 | syscall 语义 | Linux | 已有：Sentry + shim |

runsc 只会按 bundle 运行一个容器，镜像、网络和卷都归引擎层管理。缺的是引擎层和界面，多节点编排（k8s、k3s）不在本方案范围内。

## 2 总体架构

```mermaid
flowchart TB
    UI["app：WebView 界面<br/>Arcane 前端 fork"] -->|"HTTP · 127.0.0.1 + 令牌"| Arcane
    Mac["Mac docker CLI / compose"] -->|"adb forward"| API
    subgraph Engine["engine 进程（新 Worker 角色）"]
        Arcane["Arcane 后端"] --> API["Docker Engine API（自写）"]
        API --> Reg["仓库搜索 / 源配置 / 连通性测试"]
        API --> CD["containerd 2.x（库，自选插件）"]
        CD --> Snap["snapshotter + 解层器（自写）"]
        CD --> RT["运行时插件 task（自写）"]
        API --> Net["容器间二层交换机（自写）"]
    end
    RT -->|"公开 AIDL"| Sup["Supervisor"]
    Sup --> SA["容器 A：Sentry A（含 NAT 网关）+ executors"]
    Sup --> SB["容器 B：Sentry B（含 NAT 网关）+ executors"]
    Net <-->|"eth1 · unixgram"| SA
    Net <-->|"eth1 · unixgram"| SB
    SA -->|"eth0 · Android socket"| Inet["Android 网络"]
    SB -->|"eth0 · Android socket"| Inet
    CD -->|"拉取镜像"| Inet
```

| 标准部署 | Rosetta 里对应的部分 |
|---|---|
| 宿主上的 containerd | engine 进程里嵌入的 containerd |
| 每个沙箱一个 shim 进程（runsc 或 Kata 的 shim） | 运行时插件 + Supervisor，不新建进程 |
| runsc 沙箱 / Kata 虚拟机 | Sentry Worker |
| 宿主上 mount overlayfs，或经 virtio-fs 共享进虚拟机 | 宿主上只有普通目录，由 decorfs 共享；overlay 在 Sentry 里组装 |
| CNI bridge + veth | engine 里的二层交换机，容器经 eth1 连上去 |
| 宿主 iptables 的 MASQUERADE 出网，docker-proxy 或 DNAT 发布端口 | 每个 Sentry 自带的 NAT 网关和发布端口 |
| dockerd | 自写的 Docker API 层 |

依赖方向是 app → engine → workers/core。engine 对框架来说是普通调用方，框架不认识 Docker。

## 3 选型依据

### 运行时插件替代 shim 进程

containerd 2.x 的 tasks 服务通过 `ic.GetByID(plugins.RuntimePluginV2, "task")` 取运行时，并断言为 `runtime.PlatformRuntime` 接口（`plugins/services/tasks/local.go`）。注册一个同类型、同 ID 的插件，不导入内置的 shim 管理器，就能在进程内实现运行时，不需要修改 containerd 源码。

不用 shim 进程还有一个硬原因。Android 12 起，ActivityManager 监控 App fork 出的子进程（phantom process），全系统合计超过 32 个或 CPU 占用过高时直接 SIGKILL。标准 containerd 每个容器配一个 shim 进程，在手机上撑不住。Rosetta 的 Worker 由 AMS 创建，不计入这个限制；engine 本身也必须是 AMS 管理的 Service 进程，不能从 App 进程 exec 出守护进程。

### Docker API 自写，不移植 dockerd

dockerd 有三条主路径依赖宿主特权：

- 启动时检查 root 权限，除非走 rootless 模式；
- bridge 和 none 网络都要创建 netns、veth，并配置 iptables；
- 容器的根文件系统先在宿主上 mount 好，再交给运行时。

这三处都要改，补丁会落在 dockerd 最核心、变动最频繁的代码上。直接实现一层 Docker API 更可控，也有先例：socktainer 为 Apple container 做了 Docker 兼容 API，Apple container 同样每个容器一台轻量虚拟机，结构与本方案相同，它已覆盖 69 个适用接口中的 52 个。请求和响应的 JSON 类型直接使用 moby 的 api 模块，不另写一份。

### 每个容器独立 Sentry

| 收益 | 依据 |
|---|---|
| amd64 镜像直接可用 | 每个容器的 Sentry 照常注册 binfmt 规则并挂载 `/sys/kernel/xta64`，走现有 xta64 路径 |
| `docker checkpoint` 可直接实现 | 一个容器对应一个 Sentry，直接映射到 `IContainer.checkpoint` / `restore` |
| 故障隔离 | 一个容器的内核崩溃不影响其他容器 |
| 外网与发布端口不依赖 engine | 网关在各自的 Sentry 进程里，engine 重启时容器的外网连接和已发布端口不受影响 |

代价是资源：一个五服务的 compose 项目就是五个 Sentry，Kata 也做同样的取舍。成本见[设计要点](#6-设计要点)。

### 不采用的方案

| 方案 | 不采用的原因 |
|---|---|
| 一个 Sentry 里跑 dockerd + containerd + runc（类似 Docker Desktop 的虚拟机） | 所有容器共用一个内核，不符合每个容器独立 Sentry 的目标；checkpoint 只能作用于整台虚拟机 |
| 移植 dockerd | 见上文，补丁面过大 |
| Podman | 靠 conmon 作为容器进程的父进程来等待退出、转发 stdio。Sentry 由 AMS 创建，不是任何进程的子进程，模型对不上 |
| Tauri 2 / Wails v3 作为界面壳 | 见[壳](#壳) |
| Podman Desktop、Portainer 的前端 | Podman Desktop 的界面依赖 Electron 的大量接口，且以桌面为先，只作交互参考；Portainer 太重，在手机上难用 |

## 4 组件分工

| 部分 | 来源 | 要做的事 |
|---|---|---|
| containerd 2.x | 移植 | 用 GOOS=android 编译；只导入 content、metadata、images、leases、gc、transfer、events 等需要的插件；关掉 CRI、cgroups 监控和内置 snapshotter |
| 运行时插件 | 自写（Go） | Create、Start、Kill、Wait、Exec、Pids、Pause、Resume、Checkpoint、Update、Stats 一一对应 `IContainer`；自己发布 TaskExit 等事件；engine 重启后用 `listContainers` 和 Supervisor 对账 |
| snapshotter + 解层器 | 自写（Go） | snapshot 是普通目录。App UID 在宿主上执行 chown、mknod 会失败，所以解层时的属主、mode、xattr 和删除标记（whiteout）通过 decorfs 的 Go API 写入 |
| Docker API | 自写（Go） | 覆盖 containers、images、volumes、networks、exec、logs、events、system；按 Docker 的 swagger 定义和 socktainer 的覆盖清单排优先级 |
| 容器间二层交换机 | 自写（Go） | 每个 docker network 一个交换机：按源 MAC 学习，按目的 MAC 转发，广播和未知单播泛洪；IP 由 engine 分配。gvisor-tap-vsock 的 NAT、DNS、DHCP 已由 Sentry 网关承担，只剩二层转发，不再引入 |
| Arcane 后端 | 复用 | 本身就是 Docker API 客户端，编进 engine 进程原生运行 |
| 界面 | Arcane 前端 fork | 见[界面](#7-界面) |

## 5 需要授权的框架改动

| 改动 | 原因 |
|---|---|
| 分层根文件系统：rootfs 接受 containerd 的 overlay 描述（多个只读 lower 目录加一个可写 upper 目录，均为 Android 目录），每层作为 decorfs 挂载，再由 Sentry 用 gVisor overlay 组装。OCI 上的具体写法待定 | containerd 交给运行时的是一份 mount 列表，而 Android 宿主不能 mount。gVisor 只在 mount(2) 路径上要求 upper 是 tmpfs 或 9p（`third_party/gvisor/pkg/sentry/fsimpl/overlay/overlay.go:321`），Sentry 内部组装不受这个限制，不用改 gVisor 树内代码 |
| decorfs 支持删除标记（0:0 字符设备）和虚拟设备节点 | overlay 用它们表示删除。目前 `core/pkg/sentry/fsimpl/decorfs/vfs_create.go` 的 `MknodAt` 创建字符设备返回 EPERM。overlay 需要的 `trusted.*` xattr 已经支持 |
| decorfs 提供宿主侧写入 API，供 engine 进程里的解层器调用，沿用现有的跨进程桶锁 | `filesystem/` 的布局只能由 decorfs 定义，解层器不能另写一份 |
| `sandbox` 模式下额外挂接网卡：OCI 注解声明 eth1…，底层是连到 engine 交换机 unixgram socket 的 fdbased endpoint，带静态 IP、前缀和 MAC，只加本子网路由，默认路由仍走 eth0 的网关；子网与 `10.0.2.0/24` 重叠时报错 | 容器之间互通。现在 `dev.rosetta.network.extra-nics` 只能和 `none` 一起用，eth0 归网关。fdbased 是上游 netstack 已有的实现 |
| Supervisor 新增按 RoleKey 启动常驻 Worker 的公开 AIDL | 现在只有 `createContainer` 会让 Worker 出生。engine 要由 Supervisor 持有绑定，界面关闭后才能继续存活 |

## 6 设计要点

| 主题 | 做法 |
|---|---|
| 镜像拉取 | containerd 在 engine 进程里，拉取直接走 Android 网络（workers 已声明 INTERNET 权限），与容器的网关无关 |
| 镜像源 | 用 containerd 的 hosts.toml，按仓库分别配置镜像源、CA、跳过校验和明文 HTTP；docker.io、ghcr.io、quay.io 和私有仓库都可单独配置 |
| 仓库凭据 | 经 Docker API 的 `/auth` 和 `X-Registry-Auth` 传入，由 engine 保存，用 Android Keystore 加密 |
| stdio 与日志 | engine 可能被系统杀掉或重启，后台容器的输出不写进连向 engine 的管道，而是由 engine 把日志文件的 FD 交给 `IContainer.start`，重启后接着读。原始字节文件没有逐行时间戳，`docker logs --timestamps` 和 stdout/stderr 的交错顺序需要另定 |
| 交互终端 | `docker run -it` 和 `exec -it` 由 engine 在宿主侧创建 PTY，副端作为 stdio，沿用现有的真实 PTY 导入路径 |
| engine 重启 | containerd 元数据在 engine 的数据目录；容器是否存活以 Supervisor 为准，重启后对账 |
| API 访问控制 | Docker API 监听抽象 Unix socket，用 SO_PEERCRED 只接受本 App UID 和 shell UID（`adb forward` 的连接来自 adbd）。Arcane 后端监听 127.0.0.1，校验启动时生成的令牌 |
| 资源成本 | 每个容器一个 Sentry 加若干 executor，统一组件池上限 512 由所有容器共享。Sentry 的常驻内存和出生耗时要在真机 release 包上测量 |
| gomobile 打包 | 默认把 engine 的 Go 包并入现有的 gomobile 绑定，此时每个 Sentry 进程也会加载 containerd 的代码并执行它的 init。要测 Sentry 出生耗时的变化；回退明显时另定打包方式，一个 APK 里放两个 gomobile AAR 会类冲突 |

### 网络

每个容器的 Sentry 已有自己的 NAT 网关：eth0 是 `10.0.2.100/24` 与 `fd00::100/64`，经 `10.0.2.2`、`fd00::2` 访问外网，`10.0.2.3`、`fd00::3` 提供 DNS，发布端口由 Sentry 在 Android 上监听，细节见[容器网络](../runtime/network.md)。所有容器的 eth0 地址相同，互不相通，engine 只需要补上容器之间的互通。

| Docker 概念 | 对应做法 |
|---|---|
| 外网访问 | 每个容器经自己 eth0 的网关出网，engine 不在数据路径上 |
| `--network none` | `dev.gvisor.flag.network=none` |
| `-p` / `-P` | 把 `HostConfig.PortBindings` 换成 `dev.rosetta.network.ports`，TCP 和 UDP 都支持。`HostIp` 为空时用引擎的默认绑定地址，对应 daemon.json 的 `ip` 选项：Docker 默认 `0.0.0.0`，手机上默认改为 `127.0.0.1`，避免直接暴露到局域网，设置里可以改。Android 上低于 1024 的端口 App 不能监听，`-p 80:80` 会在创建时返回原错误，界面提示改用 8080 这类端口 |
| `bridge` 与自定义网络 | 每个网络一个二层交换机，在 engine 进程里。容器每加入一个网络就多一块 eth1…，带 engine 分配的静态地址，只有本子网的路由。IPAM 地址池沿用 Docker 的默认池，与 `10.0.2.0/24` 不重叠 |
| 服务名解析 | engine 像 dockerd 一样为每个容器生成 `/etc/resolv.conf`、`/etc/hosts` 和 `/etc/hostname`，以单文件 bind 挂载进去。`resolv.conf` 写 `nameserver 10.0.2.3`；同一网络上其他容器的名字、别名和 compose 服务名写进 `/etc/hosts`，成员变化时 engine 改写 |
| `--network host`、`container:<id>`，以及 compose 的 `network_mode: service:<名>` | 报错：App UID 不能接管 Android 网卡，各容器的 Sentry 也不能共享网络命名空间 |

名字解析用 hosts 文件，不在 engine 里再跑一个 DNS 服务器。这样不用实现第二套上游转发，其他名字仍由网关 DNS 经 netd 解析。代价有两个：

- **只覆盖读 hosts 的解析路径。** libc、Go、Java 的解析都会读 hosts；nslookup、dig 这类直接发 DNS 查询的工具查不到容器名。nginx 的 `resolver` 指令同样不行，它在 Docker 下指向的 `127.0.0.11` 本方案没有。
- **改写时可能被读到一半。** bind 挂载固定来源 inode，所以 hosts 文件只能原地改写，不能写临时文件再 rename；读者在写入期间可能读到不完整的内容。engine 按成员变化批量改写，缩短这个窗口。

其他限制：

- 容器之间的流量经过 engine，engine 重启期间容器之间断开，外网和发布端口不受影响。
- 没有 `host.docker.internal`：网关不把 `10.0.2.2` 映射到 Android 回环。
- 网关自身的限制（DNS 记录类型、远端 ICMP 错误等）沿用[容器网络的限制](../runtime/network.md#限制)。

## 7 界面

### 壳

直接用 androidx.webkit 的 WebView，不用 Tauri 或 Wails：

- Tauri 2 在 Android 上同样用系统 WebView，额外带一个 Rust 核心和由它的 CLI 生成的 Gradle 工程。后端是同一 APK 里的 Kotlin AIDL 和 Go，Rust 层无事可做，生成的工程还会和现有的多模块 + KSP 构建冲突。
- Wails v3 的 Android 支持官方仍标为 experimental。

前端由 Gradle 的 node 插件构建，产物进 assets，不提交到仓库。同一份前端也能在 Mac 浏览器里跑，连真机调试。API 请求走 engine 的真实 HTTP 服务，因为 WebView 的请求拦截拿不到 POST 请求体，也拦不了终端和日志流用的 WebSocket。

### 前端

fork Arcane（BSD-3-Clause），在 fork 上保留一条补丁分支，维护方式与 gVisor 子模块相同。Arcane 前端是 SvelteKit 静态单页应用，用 Tailwind 4、bits-ui / shadcn-svelte、xterm 和 CodeMirror；后端是 Go，带 OpenAPI。容器、镜像、卷、网络、compose 项目、实时日志和资源图已经具备。

需要补的部分：

- **主题**：换成看板娘配色。shadcn 的组件全部走 CSS 变量，换一套变量即可统一全站风格。
- **窄屏布局**：表格改成卡片，加底部导航。
- **Rosetta 专属页面**：引擎状态与资源、镜像源与仓库、连通性测试、端口发布。
- **信息架构**：沿用 Docker Desktop 的 Containers、Images、Volumes、Compose 四个主入口，底栏显示引擎状态和 CPU、内存、磁盘。

### 镜像仓库

拉取和认证由 containerd 完成，Docker Hub、GHCR、Quay 和私有仓库都走标准 registry 协议。搜索各家接口不统一，由 engine 按仓库类型适配，Arcane fork 的页面调用它：

| 仓库 | 搜索方式 |
|---|---|
| Docker Hub | Docker API 的 `/images/search` 转发到 Docker Hub 搜索 |
| Quay | `/api/v1/find/repositories` |
| Harbor | `/api/v2.0/search` |
| 自建 registry | `/v2/_catalog` |
| GHCR | 没有公开搜索接口，只能对已知仓库列出 tags |

连通性测试在 engine 里执行，使用与拉取相同的 hosts.toml 解析和出口。先请求 `https://<host>/v2/`，返回 200 或带 `WWW-Authenticate` 的 401 都算可达；再按认证头取 token，请求一个 manifest。结果报告 DNS、TCP、TLS、认证和 manifest 各步的耗时，以及失败在哪一步。

### 响应式布局

- 断点对齐 Android 的窗口尺寸类：compact 小于 600dp，medium 600 到 840dp，expanded 不小于 840dp。导航分别用底栏、侧边导航轨和侧栏；expanded 下改成列表加详情的双栏。
- 局部尺寸类用 CSS container queries 实现：每个面板按自己的宽度切换布局，双栏和折叠屏半屏时也各自生效。
- 全面屏的安全区和折叠屏的铰链位置由 Kotlin 通过 WindowInsets 和 Jetpack WindowManager 读取，注入为 CSS 变量，不依赖 WebView 版本对 `env()` 的支持。

### 配色

色值取自 `app/src/main/artwork/mascot_splash_still.png`，角色原画见 [design](../design/)。

| 用途 | 色值 | 取自 |
|---|---|---|
| 主色 | #FB639B | 头发 |
| 主色加深 | #E24479 | 胸前蝴蝶结 |
| 浅底、卡片 | #FBECEF、#FAD2E8 | 衬衫高光、现在的启动页背景 |
| 次色、浅底上的正文 | #61354E、#723B5C | 发带、裙子 |
| 暗色背景 | #241B2B | 现在的导航栏色 |
| 强调色 | #EC972A | 领口宝石 |

白字在 #FB639B 上的对比度约 2.9:1，在 #E24479 上约 3.9:1，都达不到正文要求的 4.5:1。原色用于大面积填充和高亮；按钮文字和小字用加深一档的粉，例如 #C2185B（白字约 5.9:1）。#61354E 在 #FBECEF 上约 8.5:1，适合作浅色主题的正文色。运行、停止、错误等状态色单独调。

### app 模块的处理

- 删除 busybox 控制台（`MainActivity` 和 `MainViewModel`），换成 WebView 页面和启动 engine 的入口。
- `OciSpec` 和 `RootfsManager` 被 CheckpointRestoreTest、RunscWaitTest、ConsoleRootfsTest 等设备测试使用，保留或移入测试代码。

## 8 分阶段

| 阶段 | 内容 | 判定标准 |
|---|---|---|
| 0 PoC（不改框架） | engine 暂放在 App 的普通 Service，Go 包临时并入现有 gomobile 绑定；嵌入 containerd，接上运行时插件，实现最小 Docker API。snapshotter 临时把镜像展平成一个目录、给每个容器复制一份，属主暂不处理。容器直接用自带的网关出网，`-p` 换成发布端口注解，生成 `resolv.conf` | Mac 的 docker CLI 经 `adb forward` 连到手机，`pull`、`run`、`exec`、`logs`、`ps`、`stop` 可用，每个容器各自一个 Sentry；`docker run alpine wget` 能访问外网，`docker run -p 8080:80 nginx` 能从 Android 的 `127.0.0.1:8080` 访问；在真机 release 包上记录容器启动耗时和内存 |
| 1 存储与常驻 | decorfs 删除标记和设备节点、宿主侧写入 API、解层器、Sentry 内的 overlay 组装；engine 改为由 Supervisor 持有的常驻 Worker | 镜像层在容器间共享、不再复制；容器 stop 再 start 后改动保留；在容器里用 apk 或 apt 装完软件，文件属主正确；关闭界面后容器继续运行 |
| 2 容器间网络 | eth1 挂接、交换机、IPAM、`/etc/hosts` 维护 | gVisor 文档里的 WordPress + MySQL compose 示例跑通 |
| 3 界面 | Arcane fork、主题、响应式布局、仓库搜索、镜像源配置、连通性测试 | 在手机、平板、折叠屏上走查通过 |
| 4 之后 | BuildKit（支持 `docker build`）、`docker checkpoint` | 按需 |

## 9 待决定

1. 是否同意 Docker API 自写、不移植 dockerd。
2. engine 的模块位置与 Go 打包方式。建议新建顶层 `engine/` 模块，Go 包并入现有 gomobile 绑定。
3. [第 5 节](#5-需要授权的框架改动)的框架改动是否授权。

## 参考

- [containerd tasks 服务源码](https://github.com/containerd/containerd/blob/main/plugins/services/tasks/local.go)
- [containerd hosts 配置](https://containerd.io/docs/2.2/hosts/)
- [Android phantom process 机制](https://github.com/agnostic-apollo/Android-Docs/blob/master/en/docs/apps/processes/phantom-cached-and-empty-processes.md)
- [socktainer](https://github.com/socktainer/socktainer) · [API 覆盖率](https://github.com/socktainer/socktainer/issues/14)
- [gVisor：Docker in gVisor](https://gvisor.dev/docs/tutorials/docker-in-gvisor/) · [Docker Compose 示例](https://gvisor.dev/docs/tutorials/docker-compose/)
- [Arcane](https://github.com/getarcaneapp/arcane)
- [Wails 路线图](https://v3.wails.io/status/)
