# 虚拟 TPM 2.0（vTPM）

[文档目录](../../README.md) · [内核能力与虚拟设备](../kernel/capabilities.md) · [Checkpoint 与 Restore](../kernel/checkpoint.md) · [应用数据目录](../../architecture/storage-layout.md) · [安全模型](../../architecture/security.md)

> 对应代码：`runtime/tpm/` · `bindings/libtpms/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/vtpm/`

**ASL 为开启 `dev.asl.tpm=true` 的容器提供独立的软件 TPM 2.0 设备（`/dev/tpm0` 与 `/dev/tpmrm0`，归属可选 `split_tpm` 分包），支持包括 `--leave-running` 与多次恢复在内的热 Checkpoint / Restore。** 永久状态经 AndroidKeyStore 硬件 TEE 包装密钥以 AES-256-GCM 静态加密落盘，不向客体暴露密钥材料，也无需生物识别或锁屏交互。

## 整体架构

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

- **按容器独立 Employee 隔离**：因 `libtpms` 持有进程级全局 C 状态，每个启用 TPM 的容器由 `SentryService` 派生独立具名子进程 `tpm:{containerId}`（`TpmService`），父子生命周期与级联回收模型与 `graphics:{containerId}` 一致（详见[服务、进程树与管理链](../process/architecture.md)）。
- **P2P D-Bus 与同步加密存储**：Sentry `extensions/vtpm` 经 P2P D-Bus `dev.asl.Tpm1`（传输规范见[P2P D-Bus 契约](../ipc/native-bindings.md)）直连 `libasl.tpm.so`；Rust 侧经 UniFFI 同步回调委托 Kotlin `EncryptedTpmStateStore` 通过 AndroidKeyStore TEE 加解密并原子落盘。
- **全生命周期热快照**：全部 `vtpm` 设备与打开句柄状态均接入 gVisor `+stateify savable`，与 Sentry Checkpoint / Restore 单文件原子联动。

## 容器接入与接口契约

完整 `dev.asl.*` 标签目录见[运行指南](../../guide/running.md#容器能力开关devasl-标签)，宿主机目录归属与清理语义见[应用数据目录](../../architecture/storage-layout.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签与注解** | `dev.asl.tpm="true"`（必选）、`dev.asl.tpm.name`（可选具名持久槽位）、内部注解 `dev.asl.tpm.socket`（`{dataDir}/run/tpm/{hex16}/tpm`） |
| **容器内接口** | `/dev/tpm0`（`10:224`，`0660`）、`/dev/tpmrm0`（动态主设备号 `:65536`，`0666`）、`/sys/class/{tpm,tpmrm}/*` 与只读 `/run/udev/data/c*`（独立于显示子系统按需挂载） |
| **宿主机进程与分包** | `OnDemand` 具名子进程 `tpm:{containerId}`（`retainSelf = true`，随父 `sentry` 级联停止），归属可选 `split_tpm` 分包（含 16 KiB 对齐 `libasl.tpm.so`、`libtpms.so` 与 `libcrypto.so`，版本明细见[第三方依赖](../../development/third-party.md)）；缺包抛出 `FeatureNotInstalledException` |
| **权限与 FGS** | 无需运行时危险权限或专用 FGS 类型 |
| **多容器与 Checkpoint** | 共享网络子容器不支持单独开启；**完整支持热 Checkpoint / Restore**（含 `--leave-running` 与同一镜像多次恢复） |

### OCI 注解与开关

| 注解 | 允许值 | 行为 |
| --- | --- | --- |
| `dev.asl.tpm` | `"true"` / `"false"`（缺省关闭） | 为独立容器派生 `tpm:{containerId}` 并暴露 `/dev/tpm0`、`/dev/tpmrm0`、sysfs 与 udev；未知值报错 |
| `dev.asl.tpm.name` | 1–64 字节 `[A-Za-z0-9._-]`（禁止 `.`、`..`） | 须配合 `dev.asl.tpm=true`；绑定具名持久化槽位（`tpm/n/{hex32}/`）跨 `docker rm` 保留身份，省略时使用匿名槽位（`tpm/c/{hex32}/`） |
| `dev.asl.tpm.socket` | 宿主机绝对路径 | 内部注解，由 `EngineService` 在 `sentrySpec` 中填充为 `{dataDir}/run/tpm/{hex16}/tpm` |

## 核心机制与不变量

### Guest 表面与内核态资源管理器（RM）

| 路径 | 主次设备号 / 权限 | 契约 |
| --- | --- | --- |
| `/dev/tpm0` | `10:224`、`0660` | 原始 TPM 2.0 命令帧接口：每次 `write` 提交完整帧并校验帧头长度，随后 `read` 消费响应，支持短读续读与 `poll`（`EPOLLIN`/`EPOLLOUT`） |
| `/dev/tpmrm0` | `动态主号:65536`、`0666` | 内核态轻量资源管理器：按打开的 FD 跟踪 `CreatePrimary`/`Load`/`LoadExternal`/`CreateLoaded`/`ContextLoad`/`StartAuthSession`/`HMAC_Start`/`HashSequenceStart` 产生的瞬态对象（`0x80xxxxxx`）与会话句柄（`0x02xxxxxx`/`0x03xxxxxx`），在 `FlushContext`/`SequenceComplete`/`EventSequenceComplete` 移除，FD 关闭或进程异常退出时自动下发 `TPM2_FlushContext` 防止 3 槽空间泄漏 |
| `/sys/class/tpm/tpm0/` 与 `/sys/class/tpmrm/tpmrm0/` | sysfs 只读 | 暴露 `dev`、`uevent`、`subsystem`、`tpm_version_major`（`2\n`）及 `/sys/dev/char/{major}:{minor}` 符号链接，供 `tpm2-tss`、`systemd` 与 `libudev` 识别 |

### 密钥分层与 AndroidKeyStore 静态加密

所有落盘文件与快照密文统一采用 `framework/foundation/kotlin` 的 `KeyStoreEnvelope`（`ASLK` v1 头 + 12 B IV + AES-256-GCM 密文与认证标签），绑定槽位 AAD 防跨槽位/跨文件重放；全部密钥设 `setUserAuthenticationRequired(false)` 支持后台静默运行，且 Android 备份与换机规则排除 `{dataDir}/tpm/`：

| 状态类别 | 磁盘路径 | AndroidKeyStore 别名 | 生命周期 |
| --- | --- | --- | --- |
| 匿名容器 vTPM | `{dataDir}/tpm/c/{sha256(containerId)[0..32]}/` | `asl.tpm.c.{hex32}` | `docker stop` 保留；收到 `container destroy`（`docker rm`）时删除目录与 KeyStore 别名 |
| 具名持久化 vTPM | `{dataDir}/tpm/n/{sha256(name)[0..32]}/` | `asl.tpm.n.{hex32}` | 跨 `docker stop` 与 `docker rm` 持久保留 |
| 临时套接字目录 | `{dataDir}/run/tpm/{sha256(containerId)[0..16]}/tpm` | — | 任务删除时立即清理 |
| 热快照信封密钥 | 内嵌于 `checkpoint.img` | `asl.tpm.checkpoint.v1` | 设备级全局密钥，支持跨容器 ID 与同一镜像多次恢复 |

### 热 Checkpoint 与 Restore

vTPM 接入 Sentry [Checkpoint 与 Restore](../kernel/checkpoint.md) 流程，实现单文件原子快照：

1. **只读捕获（`PrepareCheckpoint`）**：在 `Kernel.Pause()` 与 `ReceiveTaskStates()` 后的静止窗口内，Sentry 调用 `dev.asl.Tpm1.Snapshot`。`TpmService` 经纯只读 `TPMLIB_GetState` 捕获 `PERMANENT` / `VOLATILE` / `SAVE_STATE`（不中断活跃 TPM，保障 `--leave-running` 零扰动），以魔数 `"TSNP"` v1 打包并用设备密钥 `asl.tpm.checkpoint.v1`（AAD `"asl.tpm.checkpoint.v1"`）封装为 `ASLK` 密文经 D-Bus `ay` 返回。
2. **单文件原子提交**：密文暂存于 `vtpm.Device.savedSnapshot`（`+stateify savable`），随 `Kernel.SaveTo` 与已打开 FD 未读响应尾及 RM 句柄表一并写入 `checkpoint.img`，提交后立即清空内存副本。
3. **热恢复（`afterLoad`）**：恢复目标容器须声明 `dev.asl.tpm=true`（允许匿名或具名目标槽位）。`Kernel.LoadFrom` 触发 `afterLoad` 重连目标 `TpmService` 并调用 `dev.asl.Tpm1.Restore`；服务端先验签解密再执行 `TPMLIB_SetState` + `TPMLIB_MainInit` 热替换状态（不发送额外 `TPM2_Startup`，完整保留 PCR、会话与瞬态对象），立即以目标容器 KeyStore 密钥持久化最新 `permall`；验签失败直接报错且不破坏目标原有磁盘状态。

### 模块与契约索引

| 模块 | 职责 |
| --- | --- |
| `framework/foundation/kotlin` | `KeyStoreEnvelope` AndroidKeyStore AES-256-GCM 共享信封 |
| `bindings/libtpms` | 16 KiB 对齐独立 `libcrypto.so` 与 `libtpms.so` 及 `bindgen` 封装 |
| `contracts/dbus`、`framework/dbus` | `dev.asl.Tpm1` P2P D-Bus 单源契约与服务端底座 |
| `runtime/tpm/{rust,kotlin}` | `libasl.tpm.so`（`tpm2-protocol` 帧解析）、`TpmService`、`EncryptedTpmStateStore` 与 `TpmDriver` |
| `runtime/sentry/go/pkg/sentry/extensions/vtpm`、`runtime/engine/go` | `/dev/tpm0`/`/dev/tpmrm0`、RM 句柄追踪、热快照收发与 `docker rm` 销毁转发 |

## 能力边界与快速示例

- **安全边界**：AndroidKeyStore 保护静态落盘密文与备份隔离，防止离线提取数据目录后明文恢复 NVRAM 或跨设备复制；与项目整体[安全模型](../../architecture/security.md)一致，所有 Employee 共享同一应用 UID，不宣称对抗同 UID 原生提权或隔离恶意同应用代码。

```sh
# 匿名按容器绑定 vTPM（随 docker rm 销毁）
docker --context asl run --rm --label dev.asl.tpm=true alpine tpm2_getrandom --hex 16

# 具名持久化 vTPM（跨容器重建保留身份）
docker --context asl run --label dev.asl.tpm=true --label dev.asl.tpm.name=workstation-1 alpine tpm2_pcrread
```
