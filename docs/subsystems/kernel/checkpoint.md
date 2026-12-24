# checkpoint 与 restore

[文档目录](../../README.md) · [CLI 命令](../devtools/overview.md#runsc-命令参考) · [内核装配](capabilities.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/sentry/go/pkg/sentry/boot/` · `runtime/sentry/kotlin/` · `framework/container/kotlin/` · `runtime/tpm/`

**`runsc checkpoint` 把运行中容器的整个 gVisor 内核保存成 Android 上的一个镜像文件；`runsc restore` 在新的 sentry 里装回这个内核，guest 进程从保存时的位置继续运行。** 机制是上游 gVisor 的 `Kernel.SaveTo` / `Kernel.LoadFrom`：任务、寄存器、内存页、VFS 与网络栈一起序列化。本项目补齐树外对象的保存代码，并在恢复时重建宿主资源：decorfs 的宿主 FD、执行端进程和 stdio。

```mermaid
flowchart TB
    subgraph Save["1. checkpoint（原 Sentry）"]
        P["暂停全部任务并取回寄存器"] --> F["文件系统 PrepareSave<br/>刷回缓存 · 记录已删仍打开文件"]
        F --> W["写出 flate 压缩 checkpoint.img<br/>并 fsync + rename 原子落盘"]
        W --> K["缺省：全部进程以 0 退出<br/>--leave-running：保持运行或暂停"]
    end
    subgraph Restore["2. restore（新 Sentry）"]
        O["读取镜像头<br/>核对 root/mounts 与承诺地址容量"] --> L["LoadFrom 装回新 MemoryFile<br/>decorfs 按路径重开宿主文件"]
        L --> X["清理旧 exec 进程<br/>Kernel.Start 绑定新 stdio 续跑"]
    end
    K -. "镜像目录" .-> O
```

## 命令

```sh
devtools --device "$DEVICE_SERIAL" runsc checkpoint --image-path /data/user/0/com.github.asl.rosetta/files/checkpoints/demo demo
devtools --device "$DEVICE_SERIAL" runsc restore --bundle ./bundle --image-path /data/user/0/com.github.asl.rosetta/files/checkpoints/demo demo2
```

| 命令与选项 | 行为 |
|---|---|
| `checkpoint --image-path <目录> <ID>` | 目录是 Android 上的绝对路径，由 sentry 以应用 UID 创建；镜像写成目录下的 `checkpoint.img`。成功落盘后容器内全部进程以退出码 0 结束，等待中的 `runsc run` 随之返回 0 并删除容器 |
| `checkpoint --leave-running` | 保存后保持原运行/暂停状态 |
| `restore [--bundle <目录>] --image-path <目录> <ID>` | 用 bundle 的 `config.json` 创建新容器并从镜像恢复，像 `run` 一样转发 stdio、等待 init 退出、返回退出码并删除容器。ID 可以与保存时不同 |
| `restore --detach` | 恢复成功返回 0，不等待 init；容器与最终退出码保留到 `delete`，可用 `wait` 查询。分离 stdio 规则见 [CLI 命令](../devtools/overview.md#分离模式exec-与-wait)；失败时删除本次新建的容器 |

同一镜像可以恢复多次，每次都从保存时的状态开始。checkpoint 写入失败时容器保持原运行/暂停状态；镜像先写临时文件，`rename` 后才替换已有的 `checkpoint.img`。

### 检查镜像

将 `checkpoint.img` 复制到宿主机后可用 `devtools runsc statefile` 检查镜像头。缺省或传入 `--list` 时列出元数据键，`--get <键>` 输出该键的值。带完整性密钥的上游镜像可通过 `--key` 验证镜像头。解码镜像中的内核对象需要保存时的 Sentry 类型表，由 Android 上的 `restore` 执行。

```sh
devtools runsc statefile --list ./checkpoint.img
devtools runsc statefile --get asl.logical-capacity ./checkpoint.img
```

### 失败语义与暂停成本

内核装载失败时，新建的 sentry 终止并回收部分加载的内核和宿主资源，目标容器进入 stopped；更正镜像后须创建新容器恢复。保存侧容器与已有镜像不受恢复失败影响。

保存会同步暂停全部 guest 任务，压缩、文件同步与原子替换都在暂停窗口内。成本随已提交的内存页和被保存的文件状态增长；已删除但仍打开的宿主普通文件会先完整读入 Go 内存，编码后恢复运行时释放这份临时数据。具名宿主文件的内容不复制进镜像。

## 保存什么、重建什么

| 对象 | 处理 |
|---|---|
| 任务、寄存器、信号、定时器 | 随内核保存；暂停时由 `platform/asl` 取回完整寄存器状态 |
| guest 内存 | MemoryFile 的已提交页写入镜像，跳过全零页；恢复时装入新的 memfd |
| tmpfs、procfs、cgroup、devpts | 内容在 MemoryFile 或内核对象中，随内核保存 |
| [系统与用户 CA 根证书投影](assets-and-rootfs.md#系统与用户-ca-根证书只读同步)（`/mnt/asl/run/ssl/ca-certificates.crt`） | 上游 `tmpfs` 随内核保存，镜像头写入 `asl.ca-certs`（`"true"` / `"false"`）；恢复前先核对与当前 `dev.asl.ca-certs` 一致并校验宿主机 PEM，内核加载后以临时可写挂载原子替换为当前设备最新 CA 束（保存前已打开的旧 FD 保持旧 inode 快照，恢复后的新 `open()`、热更新与 `exec` `SSL_CERT_FILE` 均生效；未启用 CA 证书的镜像恢复后仍允许新建 `dev.asl.ca-certs=true` 子容器） |
| [多 EROFS 运行资源镜像](assets-and-rootfs.md#多-erofs-镜像与-mntasl-0555-动态只读骨架) | 由上游 `fsimpl/erofs` 按各自镜像名 `UniqueID` 随容器挂载保存，镜像头写入 `asl.resource-images` 排序清单；恢复时仅按清单调用 `Resources.OpenImageFD(name)` 经 `CtxRestoreFilesystemFDMap` 传入对应 FD，gVisor 校验 SuperBlock 一致后重开镜像，并保留 `r.resources` 与从 `/mnt/asl/opt/*` 恢复 `r.coreSubmounts`/`r.erofsMounts`（私有写时复制页按原内存语义恢复） |
| decorfs 的 dentry/inode | 保存结构与缓存的元数据，不保存宿主 FD；恢复时从挂载源逐级按名字重开，核对文件类型，重开保存时打开的读写句柄 |
| 已删除但仍被打开的 decorfs 文件与目录 | 文件内容写进镜像；恢复时在原目录临时重建、重开，再删除 |
| decorfs 中的命名管道 | 缓冲区里的数据读入镜像；恢复后先读出这些数据 |
| 共享属性映射 `decorfs/`、l2s 目录 | 不进镜像；恢复的 sentry 重新映射同一 dataDir 下的 `state` 与 `buckets/` 各桶表，属性按重开后的真实 dev/ino 查找 |
| init 的 stdio | 保存为可替换的宿主 FD；前台是 CLI 转发的管道，分离模式是 Sentry 自建的管道，跨模式恢复时 FD 类型不变。规则见 [CLI 命令](../devtools/overview.md#分离模式exec-与-wait) |
| exec 会话 | 原调用方已不存在；恢复后由 SIGKILL 终止 |
| 网络栈 | guest socket 端点随内核保存，网卡按 restore bundle 的配置重建。保存前 `r.kernelIO.stop()` 会结束由 `Connect` 建立的[宿主 TCP 转发](../devtools/overview.md#port-forward)并回收对应外部端点（`Redirect` 端点随内核关闭回收）。恢复后可以重新建立转发连接 |
| [NAT 网关](network.md#资源与生命周期) | 不保存；经 eth0 的 TCP 连接在恢复时终止，网关与发布端口按 restore bundle 重建，UDP 映射从空表开始 |
| binfmt_misc 注册表、ntsync 对象 | 随内核保存；binfmt 处理器在启动内核前重新接入 |
| [虚拟 TPM 2.0](../devices/tpm.md)（`/dev/tpm0`、`/dev/tpmrm0`） | 暂停窗口内经 `TpmRole` 无损捕获运行期 `PERMANENT + VOLATILE + SAVE_STATE`，以设备级 AndroidKeyStore 密钥 `asl.tpm.checkpoint.v1` 加密并经 `memfd` 内嵌至 `checkpoint.img`（连同已打开 FD 的未读响应尾与 RM 句柄表），不中断原 TPM（支持 `--leave-running` 与同一镜像多次恢复）；恢复时重连目标 `TpmRole`，先验签解密再热装回 `libtpms` 并立即按目标容器密钥落盘 `permall` |
| `/dev/xta64` 执行映像 | 保存配置字节；保存前撤销指向宿主 memfd 的映射，恢复时用同一配置重建 memfd |
| executor 进程、DBT 翻译结果 | 不保存；恢复的地址空间按需启动新 executor，[持久翻译缓存](../execution/cache-and-coherence.md#持久缓存的文件)照常复用。x64 的 A64 库调用按 [bridge 返回契约](../execution/x64-compat.md#bridge-直接调用)重建公开状态页的映射 |

## 契约与限制

| 项目 | 规则 |
|---|---|
| OCI root/mounts | 必须与保存时相同；镜像头记录了二者，不一致时 restore 报错。运行中的进程来自镜像，不重新执行 `process.args`；bundle 的进程配置仍用于恢复后的 exec 默认参数 |
| 宿主文件 | 保存后不能改名、删除或换成其他类型；内容与大小的变化不做核对，guest 看到恢复时的宿主内容 |
| 地址容量 | 恢复前承诺镜像记录的逻辑地址上限；新 executor 的容量不足时 restore 失败 |
| 宿主 socket | `dev.gvisor.flag.host-uds` 允许 guest 在 decorfs 中绑定宿主 UNIX socket；这种 socket 没有可保存的状态，存在时 checkpoint 报 `Cannot save endpoint with bound host socket`，容器继续运行。未开启该策略时 guest 的 UNIX socket 只在内核内，可以保存 |
| 多容器沙箱 | 沙箱内存在子容器（`len(r.subs) > 0`）时不支持 checkpoint，直接报错返回 |
| 硬件扩展、共享字体与 `host` 网络 | 开启 `dev.asl.display`（或 `virtgpu.socket`）、`dev.asl.codec`、`dev.asl.camera`、`dev.asl.bluetooth`、`dev.asl.inference`、`dev.asl.fonts`（含曾为子容器挂载过共享字体的沙箱）以及 `--network host`（`hostinet` 宿主内核 socket 不可序列化）的容器不支持 checkpoint/restore，直接报错返回 |
| 系统与用户 CA 根证书 | 镜像头 `asl.ca-certs` 必须与恢复 spec 的 `dev.asl.ca-certs` 一致；不一致或启用时缺少有效宿主机 PEM 在内核加载前直接报错 |
| 虚拟 TPM 2.0 | 含 TPM 设备的镜像恢复时目标容器必须启用 `dev.asl.tpm=true`（允许匿名或具名目标槽位）；不含 TPM 设备的镜像不能在启用 `dev.asl.tpm=true` 的容器上恢复。快照密文绑定当前设备的 AndroidKeyStore 密钥 `asl.tpm.checkpoint.v1`，跨设备恢复会验签失败 |
| 构建版本 | 镜像按类型字段表编码，只能由同一构建恢复；字段变化时 restore 报 `contains different fields` |
| 页大小 | gVisor 只支持 4 KiB 页的保存与恢复，与本项目的运行条件相同 |
| 容器 ID | 内核内部沿用保存时的 ID（任务归属、cgroup 路径、stdio 恢复键），Boss 侧的容器 ID 可以不同 |
| iptables | 恢复初始网络命名空间时重建 gVisor 默认规则。调用方重新应用自定义规则，连接跟踪从空表开始 |

上游 runsc 的 `--compression`、`--direct`、`--exclude-committed-zero-pages` 等选项没有对应实现，CLI 会拒绝。

## 实现位置

| 模块 | 职责 |
|---|---|
| `runtime/sentry/go/pkg/sentry/boot/checkpoint.go` | 暂停、抓取 vTPM 快照、写 statefile、提交后终止任务；读镜像头、`LoadFrom`、重新接入 binfmt 与 vTPM、找回 init |
| `runtime/sentry/go/pkg/roles/sentry` | 镜像目录与原子落盘、逻辑容量的记录与承诺、恢复后沿 Start 的路径跟踪 init |
| `runtime/sentry/go/pkg/sentry/fsimpl/decorfs/save_restore.go`、`restore_deleted.go` | 按上游 gofer directfs 的保存/恢复流程，经 decorfs 宿主后端重开文件；已删除但仍打开的文件独立重建 |
| `tools/stateify` | 把 gVisor 的 `go_stateify` 固定到分支基线，为树外包生成 `*_state_autogen.go` |
| `framework/container/kotlin` / `runtime/sentry/kotlin` | `SentryControl` 的 `checkpoint`、`restore`，容器从 created 经 restore 进入 running |

保存代码不随源码提交，由 Bazel（`//tools/stateify`）在每次构建时按当前源码生成，新增或修改 `+stateify savable` 类型不需要手动步骤。
