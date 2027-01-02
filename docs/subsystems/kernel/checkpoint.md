# checkpoint 与 restore

[文档目录](../../README.md) · [CLI 命令](../devtools/overview.md#runsc-命令参考) · [内核装配](capabilities.md) · [子页虚拟化](../execution/subpage-virtualization.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/sentry/go/pkg/sentry/boot/` · `runtime/sentry/kotlin/` · `framework/container/kotlin/` · `runtime/tpm/`

**`runsc checkpoint` 会把运行中容器的完整 gVisor 内核状态原子保存成 Android 上的 `checkpoint.img` 快照文件；`runsc restore` 则会启动一个新的 Sentry，把这份快照装回内核并重建宿主侧资源，让容器里的进程直接从暂停的位置接着往下跑。** 底层复用上游 gVisor 的 `Kernel.SaveTo` / `Kernel.LoadFrom` 与 `//tools/stateify` 自动生成的保存代码，本项目在此基础上补齐了 `decorfs`、多 EROFS 运行期镜像切片、虚拟 TPM（vTPM）热快照、`/dev/ntsync` 与 `/dev/xta64` 的保存与恢复链路。

```mermaid
flowchart TB
    subgraph Save["1. checkpoint（原 Sentry）"]
        P["暂停全部任务并取回寄存器现场"] --> F["文件系统 PrepareSave · 抓取 vTPM 快照"]
        F --> W["flate 压缩写入临时文件 · fsync + rename 原子落盘 checkpoint.img"]
        W --> K["默认全部进程以 0 退出 · --leave-running 保持原状态"]
    end
    subgraph Restore["2. restore（新 Sentry）"]
        O["读镜像头：核对 root/mounts · 地址容量 · CA 与 vTPM 配置"] --> L["LoadFrom 装回新 MemoryFile · decorfs 按路径重开宿主 FD"]
        L --> X["终止旧 exec 会话 · 重接 binfmt 与 vTPM · 绑定新 stdio 续跑"]
    end
    K -. "checkpoint.img 目录" .-> O
```

---

## 命令与失败语义

```sh
devtools --device "$DEVICE_SERIAL" runsc checkpoint --image-path /data/user/0/com.github.asl.rosetta/files/checkpoints/demo demo
devtools --device "$DEVICE_SERIAL" runsc restore --bundle ./bundle --image-path /data/user/0/com.github.asl.rosetta/files/checkpoints/demo demo2
devtools runsc statefile --list ./checkpoint.img
```

| 命令与选项 | 语义 |
|---|---|
| `checkpoint --image-path {dir} {id}` | `{dir}` 必须是 Android 绝对路径，快照写入 `{dir}/checkpoint.img`。默认保存成功后容器内所有进程以退出码 0 结束；加 `--leave-running` 则维持保存前的运行或暂停状态 |
| `restore [--bundle {dir}] [--detach] --image-path {dir} {id}` | 用指定 bundle 创建新容器并从快照恢复（允许更换容器 ID）。加 `--detach` 后恢复成功即返回 0，容器保留至 `delete`（完整选项见 [CLI 命令](../devtools/overview.md#runsc-命令参考)） |
| `statefile [--list \| --get {key}] [--key ...] {img}` | 直接在宿主机上查看镜像头的元数据键（如 `asl.logical-capacity`、`asl.resource-images`） |

- **可重复恢复与原子失败保障**：同一份 `checkpoint.img` 可以恢复多次。写入失败时原容器维持原状态，不会破坏目录里已有的 `checkpoint.img`；恢复失败时新建的 Sentry 会自动终止，并清理已创建的资源。
- **保存时的暂停开销**：保存过程会同步暂停所有客体（guest）任务，耗时随已提交内存页大小和需要保存的文件状态数量增长。其中“已删除但仍被打开”的普通文件会临时读入 Go 内存编码进镜像，磁盘上具名宿主文件的内容本身不进镜像。

---

## 保存什么、重建什么

| 对象 | 保存与恢复行为 |
|---|---|
| 任务、寄存器、信号、定时器 | 随内核完整保存；暂停时由 `platform/asl` 从执行端取回全部寄存器现场 |
| 客体内存与 `tmpfs` / `procfs` / `cgroup` / `devpts` | `MemoryFile` 中已提交的非零内存页和内核内存对象会写入镜像，恢复时装入新创建的 `memfd` |
| [多 EROFS 运行期镜像](assets-and-rootfs.md#多-erofs-镜像与-mntasl-0555-动态只读骨架) | 按镜像名 `UniqueID` 保存，并在镜像头记录排序后的镜像清单 `asl.resource-images`。恢复时重开切片注入最新 `(offset, length)`；被进程改写过的私有写时复制（COW）页按普通内存语义恢复 |
| [系统与用户 CA 根证书](assets-and-rootfs.md#系统与用户-ca-根证书只读同步) | 上游 `tmpfs` 随内核保存，并在镜像头记录 `asl.ca-certs` 状态。恢复并核对配置一致后，原子替换为宿主当前最新的 CA 证书束（旧 FD 仍保持旧快照） |
| `decorfs` dentry/inode、已删仍打开文件与命名管道 | 只保存元数据与结构、不存宿主 FD，恢复时按路径重开宿主文件并核对文件类型。已删但仍打开的文件和 FIFO 管道缓冲内容会写进镜像，恢复时临时重建再删或回填 |
| 共享属性表 `decorfs/` | 不进镜像。新 Sentry 重新映射同 `dataDir` 下的属性表，再按重开后的真实 `dev/ino` 查找属性 |
| init stdio 与 `exec` 会话 | init stdio 存为可替换宿主 FD（跨前台与分离模式保持管道类型一致）；旧 `exec` 会话已经没有原调用方连接，恢复后用 `SIGKILL` 终止 |
| 网络栈与 [NAT 网关](network.md#资源与生命周期) | 容器内 socket 随内核保存，但 NAT 网关与发布端口不入镜像，按 restore bundle 重建。因此经 `eth0` 的 TCP 连接会被终止、UDP 映射会清空，保存前也会先停止 `Connect` 转发 |
| `binfmt_misc`、`/dev/ntsync`、`/dev/xta64` | 随内核保存；恢复启动前重接 binfmt 处理器，并按保存下来的配置重建 `/dev/xta64` 对应的 `memfd` |
| `/sys/class/power_supply`（`AC` · `BAT0` · `hid-bat-*`） | 保存前暂停窗口内经 `Hub.LockForCheckpoint()` 隔离异步宿主推送；恢复时通过 `fsimpl/sys` 通用 `WithRestoreCustomSysfs` 将动态 `sysfs` 重绑到新 Sentry 的实时电源快照，并对账 `/run/udev/data/+power_supply:*`（即使初始快照为空，恢复后新增供电节点也会按需写入；原镜像未挂 `/run/udev` 时静默跳过）。恢复后仍存活的已打开文件（如 `BAT0/capacity`）`lseek(0)` 读到最新宿主状态，跨恢复消失的外设旧 FD 返回 `ENODEV` |
| [虚拟 TPM 2.0](../devices/tpm.md)（`/dev/tpm0` · `tpmrm0`） | 在暂停窗口内抓取 `TpmService` 的运行期状态和资源管理器（RM）句柄表，用本机 AndroidKeyStore 密钥 `asl.tpm.checkpoint.v1` 加密后嵌入镜像。恢复时先验签解密，再热装回 `libtpms` 并落盘 |
| `executor` 与 DBT 翻译缓存 | 不进镜像。恢复后按需拉起新 `executor`，照常复用共享的 `SHC3` 持久化翻译缓存（x64 场景按 [x86/x64 兼容层](../execution/x64-compat.md)重建桥接状态页） |

---

## 契约与限制

| 项目 | 规则 |
|---|---|
| OCI `root` / `mounts` | 镜像头记录保存时的 `root` 和 `mounts`，恢复时必须完全一致。进程来自镜像本身，不会重跑 `process.args`（bundle 里的进程配置仍作为后续 `exec` 的默认值） |
| 宿主文件 | 保存快照后，容器依赖的宿主文件不可改名、删除或更换类型。恢复时不核对内容或大小变化，恢复后看到的是宿主当前内容 |
| 逻辑地址容量 | 镜像记录了承诺的逻辑地址空间上限，如果恢复时新 `executor` 容量不足，restore 会直接失败 |
| 4 KiB / 16 KiB 宿主页互通 | 客体虚拟页固定为 4 KiB，同一构建版本的镜像在 4 KiB 与 16 KiB 宿主页内核间完全互通（保存前排空不可变相位缓存，恢复时对账子页回收状态，机制见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容)） |
| 支持与不支持的扩展及模式 | 容器快照支持普通容器（含默认开启的 `/sys/class/power_supply`）以及仅额外开启虚拟 TPM（vTPM）的容器。以下场景一律不支持 checkpoint 与 restore：开启了其他硬件或资源扩展（`graphics`、`codec`、`camera`、`bluetooth`、`usb`、`inference`、`fonts`）；使用 `--network host`（`hostinet` 无法序列化）；存在已绑定的宿主 UDS（`host-uds`）；多容器共享沙箱（存在子容器） |
| CA 证书与 vTPM 匹配 | 镜像头中的 `asl.ca-certs` 必须与恢复 spec 一致。含 vTPM 状态的镜像只能恢复到开启 `dev.asl.tpm=true` 的容器，反之亦然；且 vTPM 密文绑定了本机 KeyStore 密钥，不可跨设备恢复 |
| 构建版本、容器 ID 与选项 | 镜像绑定构建类型字段表，不可跨构建版本恢复。内核内部沿用原容器 ID，Supervisor 管理侧可改 ID；iptables 恢复为默认规则；CLI 会拒绝尚未实现的 `--compression`、`--direct` 与 `--exclude-committed-zero-pages` 选项 |

### 实现位置

| 模块 | 职责 |
|---|---|
| `runtime/sentry/go/pkg/sentry/boot/checkpoint.go` | 负责暂停任务、抓取 vTPM 快照、读写 statefile 与恢复重接 |
| `runtime/sentry/go/pkg/sentry` | 负责镜像目录原子落盘、容量承诺记录与 init 进程跟踪 |
| `runtime/sentry/go/pkg/sentry/fsimpl/decorfs/{save_restore,restore_deleted}.go` | 负责经 `decorfs` 宿主后端重开文件与重建已删仍打开文件 |
| `tools/stateify` | 构建期按固定基线自动生成树外包 `*_state_autogen.go`（零源码落盘） |
| `framework/container/kotlin` · `runtime/sentry/kotlin` | 提供 `SentryControl.checkpoint` / `restore` 跨进程入口 |
