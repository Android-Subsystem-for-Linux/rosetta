# 虚拟 TPM 2.0（vTPM）

[文档目录](../../README.md) · [内核能力与虚拟设备](../kernel/capabilities.md) · [Checkpoint 与 Restore](../kernel/checkpoint.md) · [应用数据目录](../../architecture/storage-layout.md) · [安全模型](../../architecture/security.md)

> 对应代码：`runtime/tpm/` · `bindings/libtpms/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/vtpm/`

**ASL 为开启 `dev.asl.tpm=true` 的容器提供独立的软件 TPM 2.0 设备（`/dev/tpm0` 与 `/dev/tpmrm0`，归属可选 `split_tpm` 分包），完整支持热 Checkpoint / Restore（包括 `--leave-running` 保持运行以及从同一快照多次恢复）。** 持久化状态会使用 AndroidKeyStore 硬件 TEE 托管的密钥以 AES-256-GCM 静态加密后再落盘，不会向容器暴露密钥材料，运行期间也不需要指纹、人脸或锁屏确认。

## 整体架构

容器里的应用（如 `tpm2-tools`、`tpm2-tss`、`openssl`）读写 `/dev/tpm0` 或 `/dev/tpmrm0` 时，TPM 2.0 命令由 Sentry 转发给该容器专属的 `TpmService` 子进程；服务端用 `libtpms` 执行命令，并将永久状态交由 AndroidKeyStore 硬件 TEE 加密落盘。

```mermaid
flowchart LR
    subgraph Guest["容器进程"]
        App["tpm2-tools · tpm2-tss · openssl"]
    end
    subgraph Sentry["Sentry Employee（Go）"]
        Dev["/dev/tpm0（10:224）· /dev/tpmrm0（dyn:65536）· RM 句柄跟踪"]
    end
    subgraph TPM["tpm:{containerId} Employee（Kotlin + Rust）"]
        Sock["P2P D-Bus dev.asl.Tpm1（run/tpm/{hex16}/tpm）"]
        Core["libasl.tpm.so（Rust）· libtpms.so + libcrypto.so"]
        Store["EncryptedTpmStateStore（KeyStoreEnvelope）"]
    end
    KS["AndroidKeyStore（硬件 TEE AES-256-GCM）"]
    Disk["{dataDir}/tpm/{c,n}/{hex32}/"]

    App -->|"read / write / poll"| Dev
    Dev <-->|"dev.asl.Tpm1"| Sock
    Sock <--> Core
    Core <-->|"UniFFI 同步回调"| Store
    Store <--> KS
    Store <--> Disk
```

- **按容器独立 Employee 隔离**：因为 `libtpms` 内部持有进程级的全局 C 状态，不能在单进程中安全混跑多个实例，所以每个开启 TPM 的容器都会由 `SentryService` 派生专属具名子进程 `tpm:{containerId}`（`TpmService`）。这套父子生命周期与级联回收模型与 `graphics:{containerId}` 相同（详见[服务、进程树与管理链](../process/architecture.md)）。
- **P2P D-Bus 与同步加密存储**：Sentry 的 `extensions/vtpm` 通过 P2P D-Bus `dev.asl.Tpm1`（传输规范见[P2P D-Bus 契约](../ipc/native-bindings.md)）直连 `libasl.tpm.so`；Rust 侧通过 UniFFI 同步回调委托 Kotlin 侧的 `EncryptedTpmStateStore`，利用 AndroidKeyStore TEE 加解密并原子写入磁盘。
- **全生命周期热快照**：所有 `vtpm` 设备与已打开句柄的状态都接入了 gVisor `+stateify savable`，可以与 Sentry Checkpoint / Restore 在单个快照文件内原子联动。

## 容器接入与接口契约

完整 `dev.asl.*` 标签目录见[能力标签字典](../../guide/labels.md)，宿主机目录归属与清理语义见[应用数据目录](../../architecture/storage-layout.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签与注解** | `dev.asl.tpm="true"`（必选）、`dev.asl.tpm.name`（可选具名持久槽位），以及内部注解 `dev.asl.tpm.socket`（`{dataDir}/run/tpm/{hex16}/tpm`） |
| **容器内接口** | `/dev/tpm0`（`10:224`，`0660`）、`/dev/tpmrm0`（动态主设备号 `:65536`，`0666`）、`/sys/class/{tpm,tpmrm}/*` 以及只读 `/run/udev/data/c*`（独立于显示子系统按需挂载） |
| **宿主机进程与分包** | `OnDemand` 具名子进程 `tpm:{containerId}`（`retainSelf = true`，随父进程 `sentry` 级联停止），归属可选 `split_tpm` 分包（内含 16 KiB 对齐的 `libasl.tpm.so`、`libtpms.so` 与 `libcrypto.so`，版本明细见[第三方依赖](../../development/third-party.md)）；缺少分包时抛出 `FeatureNotInstalledException` |
| **权限与 FGS** | 不需要运行时危险权限，也不需要专用前台服务（FGS）类型 |
| **多容器与 Checkpoint** | 共享网络子容器不能单独开启 vTPM；**完整支持热 Checkpoint / Restore**（含 `--leave-running` 与从同一快照多次恢复） |

### OCI 注解与开关

| 注解 | 允许值 | 行为 |
| --- | --- | --- |
| `dev.asl.tpm` | `"true"` / `"false"`（默认关闭） | 为独立容器派生 `tpm:{containerId}`，并在容器内暴露 `/dev/tpm0`、`/dev/tpmrm0`、sysfs 与 udev；传入未知值直接报错 |
| `dev.asl.tpm.name` | 1–64 字节 `[A-Za-z0-9._-]`（禁止 `.` 与 `..`） | 必须配合 `dev.asl.tpm=true` 使用。指定后绑定到具名持久化槽位（`tpm/n/{hex32}/`），跨越 `docker rm` 仍保留 TPM 身份；省略时使用匿名槽位（`tpm/c/{hex32}/`） |
| `dev.asl.tpm.socket` | 宿主机绝对路径 | 内部注解，由 `EngineService` 在 `sentrySpec` 中自动填充为 `{dataDir}/run/tpm/{hex16}/tpm` |

## 核心机制与不变量

### Guest 表面与内核态资源管理器（RM）

容器内同时提供原始命令设备 `/dev/tpm0` 与带句柄自动回收的资源管理器设备 `/dev/tpmrm0`，并配齐 sysfs 信息供上层工具自动探测：

| 路径 | 主次设备号 / 权限 | 契约 |
| --- | --- | --- |
| `/dev/tpm0` | `10:224`、`0660` | 原始 TPM 2.0 命令帧接口：每次 `write` 提交完整命令帧并校验帧头长度，随后通过 `read` 读取响应，支持短读续读与 `poll`（`EPOLLIN`/`EPOLLOUT`） |
| `/dev/tpmrm0` | `动态主号:65536`、`0666` | 内核态轻量资源管理器：按打开的 FD 跟踪 `CreatePrimary`、`Load`、`LoadExternal`、`CreateLoaded`、`ContextLoad`、`StartAuthSession`、`HMAC_Start` 与 `HashSequenceStart` 创建的瞬态对象（`0x80xxxxxx`）和会话句柄（`0x02xxxxxx`/`0x03xxxxxx`），在 `FlushContext`、`SequenceComplete` 或 `EventSequenceComplete` 时移除记录；FD 关闭或进程异常退出时自动下发 `TPM2_FlushContext`，防止 TPM 仅有的 3 个瞬态槽位发生泄漏 |
| `/sys/class/tpm/tpm0/` 与 `/sys/class/tpmrm/tpmrm0/` | sysfs 只读 | 暴露 `dev`、`uevent`、`subsystem`、`tpm_version_major`（`2\n`）以及 `/sys/dev/char/{major}:{minor}` 符号链接，供 `tpm2-tss`、`systemd` 与 `libudev` 识别 |

### 密钥分层与 AndroidKeyStore 静态加密

所有落盘的 TPM 状态文件和热快照密文，统一使用 `framework/foundation/kotlin/core` 中的 `KeyStoreEnvelope`（格式为 `ASLK` v1 头 + 12 B IV + AES-256-GCM 密文与认证标签），并绑定对应槽位的 AAD 以防止跨槽位或跨文件重放。全部密钥均设置 `setUserAuthenticationRequired(false)` 以支持后台静默运行，且 Android 系统备份与换机规则已排除 `{dataDir}/tpm/` 目录：

| 状态类别 | 磁盘路径 | AndroidKeyStore 别名 | 生命周期 |
| --- | --- | --- | --- |
| 匿名容器 vTPM | `{dataDir}/tpm/c/{sha256(containerId)[0..32]}/` | `asl.tpm.c.{hex32}` | `docker stop` 后保留；执行 `container destroy`（`docker rm`）时一并删除目录与 KeyStore 别名 |
| 具名持久化 vTPM | `{dataDir}/tpm/n/{sha256(name)[0..32]}/` | `asl.tpm.n.{hex32}` | 跨越 `docker stop` 与 `docker rm` 长期保留 |
| 临时套接字目录 | `{dataDir}/run/tpm/{sha256(containerId)[0..16]}/tpm` | — | 任务删除时立即清理 |
| 热快照信封密钥 | 内嵌于 `checkpoint.img` | `asl.tpm.checkpoint.v1` | 设备级全局密钥，支持跨容器 ID 以及从同一镜像多次恢复 |

### 热 Checkpoint 与 Restore

vTPM 已深度接入 Sentry 的 [Checkpoint 与 Restore](../kernel/checkpoint.md) 流程，容器内存与 TPM 内部状态一起打包在单个 `checkpoint.img` 中：

1. **只读捕获（`PrepareCheckpoint`）**：在 `Kernel.Pause()` 与 `ReceiveTaskStates()` 之后的静止窗口内，Sentry 调用 `dev.asl.Tpm1.Snapshot`。`TpmService` 通过纯只读的 `TPMLIB_GetState` 捕获 `PERMANENT`、`VOLATILE` 与 `SAVE_STATE`（不会中断正在运行的 TPM，确保 `--leave-running` 零扰动）。随后按魔数 `"TSNP"` v1 打包，用设备密钥 `asl.tpm.checkpoint.v1`（AAD `"asl.tpm.checkpoint.v1"`）封装成 `ASLK` 密文，通过 D-Bus `ay` 返回。
2. **单文件原子提交**：密文暂存在 `vtpm.Device.savedSnapshot`（`+stateify savable`）中，连同已打开 FD 上未读完的响应尾部与 RM 句柄表一起，随 `Kernel.SaveTo` 写入 `checkpoint.img`；提交完成后立即清空内存副本。
3. **热恢复（`afterLoad`）**：恢复目标容器必须同样声明 `dev.asl.tpm=true`（目标可以是匿名槽位，也可以是具名槽位）。`Kernel.LoadFrom` 触发 `afterLoad` 重连目标 `TpmService` 并调用 `dev.asl.Tpm1.Restore`。服务端先验签解密，再通过 `TPMLIB_SetState` 配合 `TPMLIB_MainInit` 热替换内部状态（不发送额外的 `TPM2_Startup`，完整保留 PCR、会话与瞬态对象），并立刻用目标容器的 KeyStore 密钥持久化最新 `permall`。如果验签失败，会直接报错且不会破坏目标槽位原有的磁盘状态。

### 模块与契约索引

| 模块 | 职责 |
| --- | --- |
| `framework/foundation/kotlin/core` | `KeyStoreEnvelope` AndroidKeyStore AES-256-GCM 共享加密信封 |
| `bindings/libtpms` | 16 KiB 对齐独立 `libcrypto.so` 与 `libtpms.so` 及 `bindgen` 封装 |
| `contracts/dbus`、`framework/dbus` | `dev.asl.Tpm1` P2P D-Bus 单源契约与服务端底座 |
| `runtime/tpm/{rust,kotlin}` | `libasl.tpm.so`（`tpm2-protocol` 帧解析）、`TpmService`、`EncryptedTpmStateStore` 与 `TpmDriver` |
| `runtime/sentry/go/pkg/sentry/extensions/vtpm`、`runtime/engine/go` | `/dev/tpm0`/`/dev/tpmrm0`、RM 句柄追踪、热快照收发与 `docker rm` 销毁转发 |

## 能力边界与快速示例

- **安全边界**：AndroidKeyStore 保护静态落盘密文与备份隔离，防止离线拷走应用数据目录后明文恢复 NVRAM 或跨设备复制状态。与项目整体[安全模型](../../architecture/security.md)一致，所有 Employee 进程共享同一个 Android 应用 UID，不宣称能对抗同 UID 下的原生提权或隔离恶意同应用代码。

```sh
# 匿名按容器绑定 vTPM（随 docker rm 销毁）
docker --context asl run --rm --label dev.asl.tpm=true alpine tpm2_getrandom --hex 16

# 具名持久化 vTPM（跨容器重建保留身份）
docker --context asl run --label dev.asl.tpm=true --label dev.asl.tpm.name=workstation-1 alpine tpm2_pcrread
```
