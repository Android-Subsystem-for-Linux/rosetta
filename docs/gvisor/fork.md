# gVisor 分支

[文档目录](../README.md) · [systrap 副本](systrap.md) · [hostcompat](hostcompat.md) · [术语表](../guide/glossary.md)

**`third_party/gvisor` 是 gVisor 的分支，工作分支为 `rosetta`。它以 gVisor `go` 分支上某个 release 的合并点为基，上面只放无法在树外实现的接入点。** 文件系统实现全部在树外的 [decorfs](../storage/decorfs/implementation.md)；systrap 平台不在这个分支里修改，它的副本在主仓 `core/`，见 [systrap 副本](systrap.md)。升级同时涉及子模块补丁和 systrap 副本，需要分别核对。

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
| 补丁系列 | 9 个提交，见下表 |
| 上游测试件 | 与基线同一 release，见[上游测试接入](../development/upstream-tests.md) |

## 补丁系列

按依赖顺序排列，每个提交一个主题：

| 提交 | 内容 | 为什么在树内 |
|---|---|---|
| `hostcompat: add Android/Linux host syscall compatibility` | 新包 `pkg/hostcompat`：statx、preadv2/pwritev2、membarrier、mmap_min_addr 的 Android 许可与回退；host VFS、向量 I/O、内存屏障与 mmap_min_addr 的树内调用点只替换包前缀 | 例外：宿主兼容放在树内，树外 decorfs 与必要的树内调用点共用，见 [hostcompat](hostcompat.md) |
| `cpuid: read host auxv and cpuinfo on Android` | Android 上也读取 auxv 与 cpuinfo，guest 才能看到 HWCAP | 上游以 `GOOS != linux` 早退 |
| `mm: only advertise [vsyscall] in maps and smaps on amd64` | arm64 不输出 `[vsyscall]` | 与 Linux 行为对齐 |
| `loader: add a kernel-scoped binary format handler` | Kernel 级的二进制格式处理器接缝；procfs 提供 `/proc/sys/fs/binfmt_misc` 挂载点，并让 VFS 识别它永久为空 | 具体的 binfmt 实现在树外；该目录由 procfs 在树内创建，子用户命名空间挂载 proc 时依赖底层目录的可见性语义 |
| `tcpip: let stacks opt out of the saved dangling endpoint set` | `stack.Options.ExcludeFromSave`：不随内核保存的栈关闭的 TCP 端点不进入 dangling 集合 | 该集合是 tcpip 包的进程级全局变量，随内核保存，TCP 端点关闭时直接加入；[NAT 网关](../runtime/network.md#资源与生命周期)的栈在树外无法把自己的端点排除出去 |
| `ipv6: handle received address unreachable and prohibited errors` | 收到的 ICMPv6 目的不可达代码 3（地址不可达）与 1（管理禁止）交给传输层，按主机不可达报告，与 ICMPv4 的对应代码相同 | 上游只处理代码 0 与 4，其余被丢弃，guest 的 TCP 连接要等到重传超时；guest netstack 的 ICMP 接收在树内。网关用这两个代码转告 Android 的 `EHOSTUNREACH` 与 `EACCES`，见[容器网络](../runtime/network.md#转发规则) |
| `overlay: support OCI-format whiteouts and caching unreferenced dentries` | `overlay.FilesystemOptions.OCIWhiteouts`：删除 X 记为空的普通文件 `.wh.X`（OCI 层与 AUFS 的格式），查找、枚举、rmdir、创建与改名都按它处理；`.wh.` 开头的名字保留，名字上限减 4。opaque 仍用 `trusted.overlay.opaque`。只有 Sentry 组装[分层 rootfs](../runtime/rootfs.md#分层-rootfs) 的内部挂载打开，mount(2) 路径不变。`overlay.FilesystemOptions.MaxCachedDentries`：引用归零的 dentry 留在父目录的 children 和按释放顺序的 LRU 里，超出上限时淘汰最久未用的；保存前与文件系统释放时全部淘汰。为 0 时与上游相同，最后一个引用释放即销毁。只有[分层 rootfs](../runtime/rootfs.md#分层-rootfs) 打开 | 删除标记由 overlay 解释；App UID 不能创建 0:0 字符设备，宿主文件系统也不应认识 overlay 的格式；上游 overlay 不缓存无引用的 dentry，每次路径解析都要在上层和每个下层重新查找每一级，每层一次 stat、两次 ACL 查询，目录再加一次 opaque xattr；runsc 的 rootfs overlay 只有一个下层且下层按独占方式缓存，代价不明显，镜像层叠出的多层 overlay 则按层数放大 |
| `overlay: open upper file read-write during copy-up of mapped files` | `copyUpMaybeSyntheticMountpointLocked` 在 `d.wrappedMappable != nil` 时以 `O_RDWR\|O_CREAT\|O_EXCL` 创建 upper 文件，而不是 `O_WRONLY` | 上游以 `O_WRONLY` 创建 upper 文件后立即对该 FD 调用 `ConfigureMMap` 切换已有映射；`decorfs`（以及上游共享模式的 Gofer）需要可读的宿主 `mmapFD`，只写 FD 会使 `ConfigureMMap` 返回 `ENODEV`（如 `dpkg` 给正在映射的 `ld-linux` 建硬链接备份失败）。copy-up 打开模式在树内决定 |
| `tcpip/bridge: use FDB for outbound unicast and stop flooding bridge-local frames` | `bridgePort.DeliverNetworkPacket` 对目的 MAC 为 bridge 本身或入端口的单播帧不再向其他端口泛洪；`BridgeEndpoint.WritePackets` 对已学入 FDB 的单播目的 MAC 只发往对应端口 | 上游 `BridgeEndpoint` 将全部发往 bridge 网关的单播入帧与全部从 bridge 发出的单播出帧复制并泛洪到桥上每个容器端口，导致空闲容器反复收到无关流量、多倍放大 `PacketBuffer` 复制与 socketpair 写入并唤醒其他容器 Sentry。`BridgeEndpoint` 的端口与 FDB 均在 `pkg/tcpip/stack` 内部 |

`pkg/sentry/fsimpl/gofer` 相对上游零定制，不删除，也不作为产品回退。上游 Gofer/LISAFS 的消息、布局、编解码与协商保持原样，产品不经过该通道。

## 升级到新的 release

1. 在子模块里找到 `go` 分支上首个包含目标 release 的合并点。
2. 以它为基新建分支，按上表顺序逐个 cherry-pick 补丁，解决冲突时保持每个提交的主题不变。
3. 在主仓同步 systrap 副本：

   ```sh
   ./gradlew systrapSync --args='merge <旧合并点> <新合并点>'
   ./gradlew -q systrapSync --args='diff' | less   # 复核 hosted 偏离没有扩大
   ```

4. 在 `tools/stateify` 里运行 `go get gvisor.dev/gvisor@<新 release 的 master 提交>`，让树外包的保存代码由同一 release 的 `go_stateify` 生成（构建时由 `:core:generateStateify` 产生）。
5. 更新 `tools/device/upstream_policy.go` 里的 release、commit 和 Bazel 版本，用 `./gradlew device --args='upstream-build'` 重新构建测试件。
6. 编译 `core`（`GOOS=android GOARCH=arm64`，默认与 `rosetta_mobile_assets` 两种标签），跑完整 baseline，用 `upstream-compare` 与上一轮逐 target/shard/body 对照。
7. 子模块指针、systrap 副本、生成器版本与测试件版本放在同一个主仓提交里；旧分支在子模块里保留为 `backup/*`。

## 规则

- 新补丁先确认无法在树外实现。能用接口、钩子或树外包解决的，不改树内代码。
- 一个提交一个主题，提交说明用英文、遵循上游风格。撤销或收窄已有补丁时重做该主题提交，不追加反向补丁；不自动推送改写后的历史。
- 不在补丁里顺带格式化或重构上游代码。
- 不修改 systrap，也不为产品接入修改上游 Gofer/LISAFS。
