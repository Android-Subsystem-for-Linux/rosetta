# 虚拟 TPM 2.0（vTPM）

[文档目录](../../README.md) · [内核能力](../kernel/capabilities.md) · [Checkpoint 与 Restore](../kernel/checkpoint.md) · [应用数据目录](../../architecture/storage-layout.md) · [安全模型](../../architecture/security.md)

> 对应代码：`runtime/tpm/` · `bindings/libtpms/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/vtpm/`

**ASL 为开启 `dev.asl.tpm=true` 的容器提供独立的软件 TPM 2.0 设备（`/dev/tpm0` 与 `/dev/tpmrm0`），支持包括 `--leave-running` 与多次恢复在内的热 Checkpoint / Restore。** 永久状态经 AndroidKeyStore 硬件 TEE 包装密钥以 AES-256-GCM 静态加密落盘，不向客体暴露密钥材料，也无需生物识别或锁屏交互。

## 整体架构

由于 `libtpms` 使用进程级全局 C 状态，每个启用 TPM 的容器由 `SentryService` 经 Supervisor 派生独立的 `tpm:<containerId>` Employee（`TpmService`），采用与 `graphics:<containerId>` 一致的父子生命周期与级联回收模型：

```mermaid
flowchart LR
    subgraph Guest["容器进程"]
        App["tpm2-tools / tpm2-tss / openssl"]
    end
    subgraph Sentry["Sentry Employee（Go）"]
        Dev["/dev/tpm0 (10:224)<br/>/dev/tpmrm0 (&lt;dyn&gt;:65536)<br/>vtpm.Device + RM 句柄跟踪"]
    end
    subgraph TPM["tpm:&lt;containerId&gt; Employee（Kotlin + Rust）"]
        Sock["P2P D-Bus dev.asl.Tpm1<br/>run/tpm/&lt;hex16&gt;/tpm"]
        Core["libasl.tpm.so（Rust）<br/>libtpms.so + libcrypto.so"]
        Store["EncryptedTpmStateStore<br/>KeyStoreEnvelope"]
    end
    KS["AndroidKeyStore<br/>硬件 TEE AES-256-GCM"]
    Disk["&lt;dataDir&gt;/tpm/{c,n}/&lt;hex32&gt;/"]

    App -->|read / write / poll| Dev
    Dev <-->|dev.asl.Tpm1| Sock
    Sock <--> Core
    Core <-->|UniFFI 同步回调| Store
    Store <--> KS
    Store <--> Disk
```

## OCI 注解与开关

| 注解 | 允许值 | 行为 |
| --- | --- | --- |
| `dev.asl.tpm` | `"true"` / `"false"`（缺省关闭） | 为独立容器派生 `tpm:<containerId>` Employee，并暴露 `/dev/tpm0`、`/dev/tpmrm0`、sysfs 与 udev 条目。未知值报错，不支持共享网络子容器，未安装可选 `split_tpm` 时返回 `FeatureNotInstalledException` |
| `dev.asl.tpm.name` | 1～64 字节 `[A-Za-z0-9._-]`（禁止 `.`、`..`） | 可选，须配合 `dev.asl.tpm=true`。绑定具名持久化槽位（`tpm/n/<hex32>/`），跨 `docker rm` 保留身份；不设时使用匿名槽位（`tpm/c/<hex32>/`） |
| `dev.asl.tpm.socket` | 宿主机绝对路径 | 内部注解，由 `EngineService` 在 `sentrySpec` 中自动填充为 `<dataDir>/run/tpm/<hex16>/tpm` 供 Sentry 连接 |

```sh
# 需先在宿主机启动 Docker 隧道：devtools docker

# 匿名按容器绑定 vTPM（随 docker rm 销毁）
docker --context asl run --rm --label dev.asl.tpm=true alpine ...

# 具名持久化 vTPM（跨容器重建保留）
docker --context asl run --label dev.asl.tpm=true --label dev.asl.tpm.name=workstation-1 alpine ...
```

## Guest 表面与资源管理器（RM）语义

| 路径 | 主次设备号 / 权限 | 契约 |
| --- | --- | --- |
| `/dev/tpm0` | `10:224`、`0660` | 原始 TPM 2.0 命令帧接口：每次 `write` 提交完整命令帧并校验帧头长度，随后 `read` 消费响应，支持短读续读与 `poll`（`EPOLLIN` / `EPOLLOUT`） |
| `/dev/tpmrm0` | `<动态分配>:65536`、`0666` | 内核态轻量资源管理器：按打开的 FD 跟踪瞬态对象与会话句柄，FD 关闭或进程异常退出时自动下发 `TPM2_FlushContext`，防止 3 槽瞬态空间泄漏 |
| `/sys/class/tpm/tpm0/` | sysfs 只读 | 暴露 `dev`、`uevent`、`subsystem` 与 `tpm_version_major`（`2\n`），供 `tpm2-tss`、`systemd` 与 `libudev` 识别 |
| `/sys/class/tpmrm/tpmrm0/` | sysfs 只读 | 暴露 `dev`、`uevent`、`subsystem` 及 `/sys/dev/char/<major>:<minor>` 符号链接 |
| `/run/udev/data/c<major>:<minor>` | 只读 tmpfs | 预置 `c10:224` 与 `c<rmMajor>:65536` udev 数据库记录与 `systemd` 标签，独立于显示子系统按需挂载 |

- **RM 句柄跟踪细则**：`/dev/tpmrm0` 自动登记 `CreatePrimary`、`Load`、`LoadExternal`、`CreateLoaded`、`ContextLoad`、`StartAuthSession`、`HMAC_Start` 与 `HashSequenceStart` 产生的瞬态对象（`0x80xxxxxx`）和会话句柄（`0x02xxxxxx` / `0x03xxxxxx`），在 `FlushContext`、`SequenceComplete` 或 `EventSequenceComplete` 时移除，并在 FD 释放时清理所有残留句柄。

## 密钥分层、持久化与销毁语义

所有落盘文件与快照密文统一采用 `framework/foundation/kotlin` 的 `KeyStoreEnvelope`（`ASLK` v1 头 + 12 B IV + AES-256-GCM 密文与认证标签），并绑定槽位 AAD 防止密文跨槽位或跨文件重放。每个 KeyStore 密钥均设置 `setUserAuthenticationRequired(false)` 以支持后台静默运行。

| 状态类别 | 磁盘路径 | AndroidKeyStore 别名 | 生命周期 |
| --- | --- | --- | --- |
| 匿名容器 vTPM | `<dataDir>/tpm/c/<sha256(containerId)[0..32]>/` | `asl.tpm.c.<hex32>` | `docker stop` 保留；收到 Docker Engine `container destroy`（`docker rm`）时删除磁盘目录与 KeyStore 别名 |
| 具名持久化 vTPM | `<dataDir>/tpm/n/<sha256(name)[0..32]>/` | `asl.tpm.n.<hex32>` | 跨 `docker stop` 与 `docker rm` 持久保留 |
| 临时套接字目录 | `<dataDir>/run/tpm/<sha256(containerId)[0..16]>/tpm` | — | 任务删除时立即清理 |
| 热快照信封密钥 | 内嵌于 `checkpoint.img` | `asl.tpm.checkpoint.v1` | 设备级全局密钥，支持跨容器 ID 恢复与同一镜像多次恢复 |

Android 自动备份与设备迁移规则（`backup_rules.xml` / `data_extraction_rules.xml`）排除 `<dataDir>/tpm/`，因为 AndroidKeyStore 密钥硬件绑定于当前设备且无法随备份导出。

## 热 Checkpoint 与 Restore

vTPM 完整接入 Sentry 的 `Checkpoint` / `Restore` 流程，支持 `--leave-running` 与同一镜像的多次恢复：

1. **保存（`PrepareCheckpoint`）**：
   - 在 `Kernel.Pause()` 与 `ReceiveTaskStates()` 之后、所有客体任务静止的窗口内，Sentry 调用 `dev.asl.Tpm1.Snapshot`。
   - `TpmService` 通过 `TPMLIB_GetState` 捕获运行期全部状态（`PERMANENT`、`VOLATILE` 与 `SAVE_STATE`）；该操作纯只读、不中断活跃 TPM，保证 `--leave-running` 零扰动。
   - 状态经魔数 `"TSNP"`、版本号（`1`）与分段长度（`permanent` / `volatile` / `save_state`）打包后，以设备级密钥 `asl.tpm.checkpoint.v1`（AAD `"asl.tpm.checkpoint.v1"`）封装成 `ASLK` 密文（由 AES-256-GCM 认证标签保障完整性），直接作为 D-Bus 字节数组（`ay`）回传 Sentry。
2. **单文件原子提交**：密文暂存于 `vtpm.Device.savedSnapshot`（`+stateify savable`），随 `Kernel.SaveTo` 一并写入 `checkpoint.img`（含已打开 `/dev/tpm0`、`/dev/tpmrm0` FD 的未读响应尾与 RM 句柄表），提交后立即清空内存副本。
3. **恢复（`afterLoad`）**：
   - 恢复目标容器须声明 `dev.asl.tpm=true`，允许匿名或具名目标槽位。
   - `Kernel.LoadFrom` 触发 `vtpm.Device.afterLoad`，重连目标 `TpmService` 套接字并经 `dev.asl.Tpm1.Restore` 传入密文字节数组（`ay`）。
   - `TpmService` 先验签解密并校验快照帧，随后通过 `TPMLIB_SetState` + `TPMLIB_MainInit` 热替换状态（不发送额外 `TPM2_Startup`，完整保留 PCR、会话与瞬态对象），并立即用目标容器的 KeyStore 密钥将最新 `permall` 落盘。验签失败时直接报错，目标原有磁盘状态不受破坏。

## 契约边界与实现位置

| 模块 | 职责 |
| --- | --- |
| `framework/foundation/kotlin`（`KeyStoreEnvelope`） | AndroidKeyStore AES-256-GCM 共享信封编解码，由 WebUI 凭据与 vTPM 复用 |
| `bindings/libtpms` | 独立 16 KB 对齐 `libcrypto.so`（OpenSSL `4.1.1.bcr.2`）与 `libtpms.so`（`v0.10.3`）及 `bindgen` 封装 |
| `contracts/dbus`、`framework/dbus` | `dev.asl.Tpm1` P2P D-Bus 单源契约与服务端底座（经 `//bazel/rules:dbus_go.bzl` 自动生成 Go 客户端） |
| `framework/container/kotlin:driver` | 宿主容器驱动 SPI（`ContainerDriver`、`DriverPlan`、`ContainerDriverRegistry`） |
| `runtime/tpm/rust`、`runtime/tpm/kotlin`（`split_tpm`） | `libasl.tpm.so`（会话服务与 `tpm2-protocol` 帧解析）、UniFFI 绑定、`TpmArguments`、`TpmService`、`EncryptedTpmStateStore` 与 `TpmDriver` |
| `runtime/sentry/go/pkg/sentry/extensions/vtpm` | Sentry `/dev/tpm0`、`/dev/tpmrm0`、sysfs、`+stateify savable` 与热快照收发 |
| `runtime/engine/go` | `dev.asl.tpm*` 注解校验、套接字目录准备与 Docker `container destroy` 清理转发 |

## 安全边界

- AndroidKeyStore 保护的是**静态存储**（落盘密文与备份隔离），防止离线提取应用数据目录后明文恢复 TPM NVRAM 或跨设备复制状态。
- 与项目整体[安全模型](../../architecture/security.md)一致，所有 Employee 运行于同一普通应用 UID；若容器突破 DBT 或宿主原生代码取得同 UID 执行权，攻击者可直接调用同一应用的 AndroidKeyStore 别名，因此本机制不宣称对抗同 UID 原生提权或隔离恶意同应用代码。
