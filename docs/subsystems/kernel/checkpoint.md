# checkpoint 与 restore

[文档目录](../../README.md) · [CLI 命令](../devtools/overview.md#runsc-命令参考) · [内核装配](capabilities.md) · [子页虚拟化](../execution/subpage-virtualization.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/sentry/go/pkg/sentry/boot/` · `runtime/sentry/kotlin/` · `framework/container/kotlin/` · `runtime/tpm/`

**`runsc checkpoint` 将运行中容器的完整 gVisor 内核状态原子保存为 Android 上的 `checkpoint.img`；`runsc restore` 在新 Sentry 中装回该内核并重建宿主资源，使 guest 进程从保存点继续执行。** 底层复用上游 `Kernel.SaveTo`/`Kernel.LoadFrom` 与 `//tools/stateify` 自动生成的保存代码，本项目补齐 `decorfs`、多 EROFS 切片、vTPM 热快照、`/dev/ntsync` 与 `/dev/xta64` 的保存/恢复链路。

```mermaid
flowchart TB
    subgraph Save["1. checkpoint（原 Sentry）"]
        P["暂停全部任务并取回寄存器"] --> F["文件系统 PrepareSave · 抓取 vTPM 快照"]
        F --> W["flate 压缩写出临时文件 · fsync + rename 落盘 checkpoint.img"]
        W --> K["缺省全部进程以 0 退出 · --leave-running 保持原状态"]
    end
    subgraph Restore["2. restore（新 Sentry）"]
        O["读镜像头：核对 root/mounts · 承诺地址容量 · CA/vTPM 契约"] --> L["LoadFrom 装回新 MemoryFile · decorfs 按路径重开宿主 FD"]
        L --> X["清理旧 exec · 重接 binfmt 与 vTPM · 绑定新 stdio 续跑"]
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
| `checkpoint --image-path {dir} {id}` | `{dir}` 为 Android 绝对路径，写入 `{dir}/checkpoint.img`；成功后容器全部进程以退出码 0 结束（`--leave-running` 保持原运行/暂停态） |
| `restore [--bundle {dir}] [--detach] --image-path {dir} {id}` | 用 bundle 创建新容器并恢复（允许更换容器 ID）；`--detach` 恢复成功即返 0 并保留至 `delete`（完整选项见 [CLI 命令](../devtools/overview.md#runsc-命令参考)） |
| `statefile [--list \| --get {key}] [--key ...] {img}` | 宿主机查看镜像头元数据键（如 `asl.logical-capacity`、`asl.resource-images`） |

- **原子性与暂停成本**：同一镜像可多次恢复；写入失败时容器维持原状态且不破坏已有 `checkpoint.img`；恢复失败时新建 Sentry 自动终止并清理部分资源。保存同步暂停全部 guest 任务，耗时随已提交内存页与被保存文件状态增长（已删仍打开的普通文件临时读入 Go 内存编码，具名宿主文件内容不进镜像）。

---

## 保存什么、重建什么

| 对象 | 保存与恢复行为 |
|---|---|
| 任务、寄存器、信号、定时器 | 随内核保存；暂停时由 `platform/asl` 取回完整现场 |
| guest 内存与 `tmpfs`/`procfs`/`cgroup`/`devpts` | `MemoryFile` 已提交非零页与内核内存对象写入镜像，恢复时装入新 `memfd` |
| [多 EROFS 运行期镜像](assets-and-rootfs.md#多-erofs-镜像与-mntasl-0555-动态只读骨架) | 按镜像名 `UniqueID` 保存并在镜像头记排序清单 `asl.resource-images`；恢复时重开切片注入最新 `(offset, length)`，私有 COW 页按内存语义恢复 |
| [系统与用户 CA 根证书](assets-and-rootfs.md#系统与用户-ca-根证书只读同步) | 上游 `tmpfs` 随内核保存并记镜像头 `asl.ca-certs`；恢复核对一致后原子替换为宿主最新 CA 束（旧 FD 保持原快照） |
| `decorfs` dentry/inode、已删仍打开文件与命名管道 | 保存元数据与结构、不存宿主 FD，恢复按路径重开并核对类型；已删仍打开文件与 FIFO 缓冲内容写入镜像，恢复时临时重建再删或回填 |
| 共享属性表 `decorfs/` | 不进镜像；新 Sentry 重映同 `dataDir` 下的属性表并按重开后的真实 `dev/ino` 查找 |
| init stdio 与 `exec` 会话 | init stdio 存为可替换宿主 FD（跨前台/分离模式保持管道类型一致）；旧 `exec` 会话无原调用方，恢复后由 `SIGKILL` 终止 |
| 网络栈与 [NAT 网关](network.md#资源与生命周期) | guest socket 随内核保存，网关与发布端口不入镜像、按 restore bundle 重建（经 `eth0` 的 TCP 连接终止、UDP 清空，保存前停止 `Connect` 转发） |
| `binfmt_misc`、`/dev/ntsync`、`/dev/xta64` | 随内核保存；恢复启动前重接 binfmt 处理器并按保存配置重建 `/dev/xta64` memfd |
| [虚拟 TPM 2.0](../devices/tpm.md)（`/dev/tpm0` · `tpmrm0`） | 暂停窗口内抓 `TpmService` 运行期状态与 RM 句柄表，以本机 AndroidKeyStore 密钥 `asl.tpm.checkpoint.v1` 加密嵌入镜像；恢复验签解密后热装回 `libtpms` 并落盘 |
| `executor` 与 DBT 翻译缓存 | 不进镜像；恢复后按需启动新 `executor` 并照常复用共享 `SHC3` 持久缓存（x64 按 [x86/x64 兼容层](../execution/x64-compat.md)重建桥接状态页） |

---

## 契约与限制

| 项目 | 规则 |
|---|---|
| OCI `root`/`mounts` | 镜像头记录二者，恢复时必须一致；进程来自镜像，不重跑 `process.args`（bundle 进程配置仍作后续 `exec` 默认值） |
| 宿主文件 | 保存后不可改名、删除或换类型；不核对内容/大小变化，恢复后见宿主当前内容 |
| 逻辑地址容量 | 镜像记录逻辑地址上限，新 executor 容量不足时 restore 失败 |
| 4 KiB / 16 KiB 宿主页互通 | 客体虚拟页恒为 4 KiB，同一构建的镜像在 4 KiB 与 16 KiB 宿主页内核间完全互通（保存前排空不可变相位缓存、恢复时对账子页回收状态，机制见[双宿主页与子页虚拟化](../execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容)） |
| 不支持的扩展与模式 | 多容器沙箱（存在子容器）、`--network host`（`hostinet` 不可序列化）、存在已绑定宿主 UDS（`host-uds`）、以及开启 `graphics`/`codec`/`camera`/`bluetooth`/`usb`/`inference`/`fonts` 任一能力的容器均拒绝 checkpoint/restore |
| CA 证书与 vTPM 匹配 | 镜像头 `asl.ca-certs` 须与恢复 spec 一致；含 vTPM 的镜像必须恢复到 `dev.asl.tpm=true` 容器（反之亦然），且密文绑定本机 KeyStore 密钥不可跨设备恢复 |
| 构建版本、容器 ID 与选项 | 镜像绑定构建类型字段表，不可跨构建恢复；内核内部沿用原容器 ID，Supervisor 侧可改 ID；iptables 恢复默认规则；CLI 拒绝未实现的 `--compression`/`--direct`/`--exclude-committed-zero-pages` |

### 实现位置

| 模块 | 职责 |
|---|---|
| `runtime/sentry/go/pkg/sentry/boot/checkpoint.go` | 暂停、vTPM 快照抓取、statefile 读写与恢复重接 |
| `runtime/sentry/go/pkg/roles/sentry` | 镜像目录原子落盘、容量记录承诺与 init 跟踪 |
| `runtime/sentry/go/pkg/sentry/fsimpl/decorfs/{save_restore,restore_deleted}.go` | 经 `decorfs` 宿主后端重开文件与重建已删仍打开文件 |
| `tools/stateify` | 构建期按固定基线自动生成树外包 `*_state_autogen.go`（零源码落盘） |
| `framework/container/kotlin` · `runtime/sentry/kotlin` | `SentryControl.checkpoint`/`restore` 跨进程入口 |
