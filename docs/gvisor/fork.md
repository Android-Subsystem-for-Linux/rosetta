# gVisor 分支

[文档目录](../README.md) · [systrap 副本](systrap.md) · [hostcompat](hostcompat.md) · [术语表](../guide/glossary.md)

**`3rdparty/gvisor` 是 gVisor 的分支，工作分支为 `rosetta`。它以 gVisor `go` 分支上某个 release 的合并点为基，上面只放无法在树外实现的接入点。** 文件系统实现全部在树外的 [decorfs](../storage/decorfs/implementation.md)；systrap 平台不在这个分支里修改，它的副本在主仓 `runtime/sentry/`，见 [systrap 副本](systrap.md)。升级同时涉及子模块补丁和 systrap 副本，需要分别核对。

```mermaid
flowchart LR
    U["选定上游 release 合并点"] --> P["按主题重放最小补丁"]
    P --> S["三方合并 systrap 副本"]
    S --> D["审计全部差异"]
    D --> T["构建、定点测试与完整验收"]
```

## 当前基线

| 项目 | 值 |
|---|---|
| 上游 release | `release-20261109.0`（master `a0e6be6f`） |
| go 分支合并点 | `c36d70fce` |
| 补丁系列 | 12 个提交，见下表 |
| 上游测试件 | 与基线同一 release，见[上游测试接入](../testing/upstream-tests.md) |

## 补丁系列

按依赖顺序排列，每个提交一个主题：

| 提交 | 内容 | 为什么在树内 |
|---|---|---|
| `hostcompat: add Android/Linux host syscall compatibility` | 新包 `pkg/hostcompat`：statx、preadv2/pwritev2、membarrier、mmap_min_addr 的 Android 许可与回退；host VFS、向量 I/O、内存屏障与 mmap_min_addr 的树内调用点只替换包前缀 | 例外：宿主兼容放在树内，树外 decorfs 与必要的树内调用点共用，见 [hostcompat](hostcompat.md) |
| `cpuid: read host auxv and cpuinfo on Android` | Android 上也读取 auxv 与 cpuinfo，guest 才能看到 HWCAP；`/proc/self/auxv` 要求进程可转储，见 [Worker 启动](../workers/lifecycle.md#启动) | 上游以 `GOOS != linux` 早退 |
| `mm: only advertise [vsyscall] in maps and smaps on amd64` | arm64 不输出 `[vsyscall]` | 与 Linux 行为对齐 |
| `loader: add a kernel-scoped binary format handler` | Kernel 级的二进制格式处理器接缝；procfs 提供 `/proc/sys/fs/binfmt_misc` 挂载点，并让 VFS 识别它永久为空 | 具体的 binfmt 实现在树外；该目录由 procfs 在树内创建，子用户命名空间挂载 proc 时依赖底层目录的可见性语义 |
| `tcpip: let stacks opt out of the saved dangling endpoint set` | `stack.Options.ExcludeFromSave`：不随内核保存的栈关闭的 TCP 端点不进入 dangling 集合 | 该集合是 tcpip 包的进程级全局变量，随内核保存，TCP 端点关闭时直接加入；[NAT 网关](../runtime/network.md#资源与生命周期)的栈在树外无法把自己的端点排除出去 |
| `ipv6: handle received address unreachable and prohibited errors` | 收到的 ICMPv6 目的不可达代码 3（地址不可达）与 1（管理禁止）交给传输层，按主机不可达报告，与 ICMPv4 的对应代码相同 | 上游只处理代码 0 与 4，其余被丢弃，guest 的 TCP 连接要等到重传超时；guest netstack 的 ICMP 接收在树内。网关用这两个代码转告 Android 的 `EHOSTUNREACH` 与 `EACCES`，见[容器网络](../runtime/network.md#转发规则) |
| `overlay: support OCI whiteouts, dentry caching, and read-write mapped copy-up` | `overlay.FilesystemOptions.OCIWhiteouts`：删除 X 记为空的普通文件 `.wh.X`（OCI 层与 AUFS 的格式），查找、枚举、rmdir、创建与改名都按它处理；`.wh.` 开头的名字保留，名字上限减 4；opaque 仍用 `trusted.overlay.opaque`。`overlay.FilesystemOptions.MaxCachedDentries`：引用归零的 dentry 留在父目录的 children 和按释放顺序的 LRU 里，超出上限时淘汰最久未用的，保存前与释放时全部淘汰。`copyUpMaybeSyntheticMountpointLocked` 在 `d.wrappedMappable != nil` 时以 `O_RDWR\|O_CREAT\|O_EXCL` 打开 upper 文件 | 删除标记由 overlay 解释，App UID 不能创建 0:0 字符设备；上游 overlay 不缓存无引用 dentry 导致多层镜像路径解析按层数放大；上游以 `O_WRONLY` 创建 upper 文件后立即调用 `ConfigureMMap` 切换已有映射，`decorfs` 需要可读宿主 `mmapFD`（否则 `dpkg` 备份映射中的 `ld-linux` 报 `ENODEV`）。三项均在 `pkg/sentry/fsimpl/overlay` 树内控制，mount(2) 路径保持默认 |
| `tcpip/bridge: use FDB for outbound unicast and stop flooding bridge-local frames` | `bridgePort.DeliverNetworkPacket` 对目的 MAC 为 bridge 本身或入端口的单播帧不再向其他端口泛洪；`BridgeEndpoint.WritePackets` 对已学入 FDB 的单播目的 MAC 只发往对应端口 | 上游 `BridgeEndpoint` 将全部发往 bridge 网关的单播入帧与全部从 bridge 发出的单播出帧复制并泛洪到桥上每个容器端口，导致空闲容器反复收到无关流量、多倍放大 `PacketBuffer` 复制与 socketpair 写入并唤醒其他容器 Sentry。`BridgeEndpoint` 的端口与 FDB 均在 `pkg/tcpip/stack` 内部 |
| `kernel: expose optional address space process naming notifications` | 可选的 `ProcessNameObserver` 在 task 创建、恢复（`Kernel.Start` 一次性重建）、成功 exec（原地更新名称以保持代表进程组稳定）、leader 改名和组退出（复用原有临界区、不在普通线程路径加 TaskSet 锁）时发布地址空间的 ThreadGroup 名称 | task image、leader 与 MM 的生命周期在树内；树外只实现名称选择与宿主交付，不在每次 Context Switch 读取名称 |
| `unix: add HostRightsExporter hook for HostSender.Send and preserve rights on EWOULDBLOCK` | 为 `transport.HostSender` / `SCMSender` 增加可选 `HostRightsExporter` 与 `RightsPreparer` 钩子：在 `Socket.SendMsg` 获取 `mm.activeMu` 与端点锁前先准备待导出宿主 FD，发送期由调用方导出 `SCM_RIGHTS` FD 数组并在宿主内核实际消费后释放；同时修复 `SendMsg` / `EndpointWriter` 在 `EWOULDBLOCK` 阻塞重试时丢失 `Control.Rights` 的问题 | `HostSender` 与 `Socket.SendMsg` 的发送、阻塞重试与引用释放都在树内；树外 `decorfs` 通过该通用钩子跨边界导出 `dmabuf`、`sync_file`、`tmpfs` memfd 与管道，不复制整套 Unix Socket 实现 |
| `tmpfs: lazily promote regular files to a host memfd on PrepareHostMemFD` | 为 `tmpfs` 常规文件提供 `PrepareHostMemFD` / `HostMemFD` 惰性提升接口：在持有 `inode.mu`/`mapsMu` 下撤回共享执行器 PTE（保留 `MAP_PRIVATE` CoW 页）、校验 `translateGen` 无并发缺页竞争、将已有内容与 `F_SEAL_SHRINK`/`F_SEAL_GROW` 迁移至独立宿主 memfd 并通过 `MmapCachedFile` 与 `hostfd.Preadv2`/`Pwritev2` 提供读写与截断，释放旧 `MemoryFile` 页记账并拒绝 checkpoint 保存 | `tmpfs.regularFile` 的段表、`mappings` 失效与锁顺序完全在树内；供树外在经宿主 UDS `SCM_RIGHTS` 导出 `wl_shm` 缓冲时实现零拷贝共享内存，普通未导出 tmpfs 文件零额外开销 |
| `fsutil/host: map read-only cached files privately and enforce write seals` | `MmapCachedFile` 映射只读块（含 `RegenerateMappings`）改用 `MAP_PRIVATE`，避免带 `F_SEAL_WRITE`/`F_SEAL_FUTURE_WRITE` 的宿主 memfd 在只读映射时返回 `EPERM`；`host.fileDescription.ConfigureMMap` 对带写封存的宿主文件直接拒绝可写 `MAP_SHARED`（返回 `EPERM`） | 宿主只读映射与 `hostfs` `ConfigureMMap` 均在树内，与 Linux 封存 memfd 语义对齐（覆盖 Wayland XKB keymap 与 dma-buf 格式表等只读封存 memfd） |

`pkg/sentry/fsimpl/gofer` 相对上游零定制，不删除，也不作为产品回退。上游 Gofer/LISAFS 的消息、布局、编解码与协商保持原样，产品不经过该通道。

## 升级到新的 release

1. 在子模块里找到 `go` 分支上首个包含目标 release 的合并点。
2. 以它为基新建分支，按上表顺序逐个 cherry-pick 补丁，解决冲突时保持每个提交的主题不变。
3. 在主仓同步 systrap 副本：

   ```sh
   bazel run //tools/systrap-sync -- merge <旧合并点> <新合并点>
   bazel run //tools/systrap-sync -- diff | less   # 复核 hosted 偏离没有扩大
   ```

4. 在 `tools/stateify` 里运行 `go get gvisor.dev/gvisor@<新 release 的 master 提交>`（并同步 `MODULE.bazel` 锁），让树外包的保存代码由同一 release 的 `go_stateify` 在 Bazel 输出树中生成。
5. 更新 `tools/device/upstream_policy.go` 里的 release、commit 和 Bazel 版本，用 `bazel run //tools/device -- upstream-build` 重新构建测试件。
6. 运行 `bazel test //...` 与 `android/gradlew -p android qualityCheck :app:assembleDebug :app:assembleDebugAndroidTest --warning-mode fail`，跑完整 baseline，用 `bazel run //tools/device -- upstream-compare` 与上一轮逐 target/shard/body 对照。
7. 子模块指针、systrap 副本、生成器版本与测试件版本放在同一个主仓提交里；旧分支头在 fork 里保留为 `archive/*` tag。

## 规则

补丁、提交与分支改写的规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md#gvisor)。
