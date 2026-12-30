# runtime/tpm 模块约定

本文件覆盖宿主软件 TPM 2.0 扩展 `runtime/tpm/{kotlin,rust}/`，与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。`libtpms` 原生封装见 [bindings/AGENTS.md](../../bindings/AGENTS.md)，架构见 [docs/subsystems/devices/tpm.md](../../docs/subsystems/devices/tpm.md)。

## 模块边界

- `runtime/tpm/kotlin` 仅依赖 `framework/{foundation/kotlin/core,process/api,container/kotlin/driver}` 与 `contracts/parcel/process`（复用空令牌 `Binder`，零 `@BinderService`、零兄弟 `runtime/*`、零 `//app`）；归属可选 `split_tpm`（同包打包 `libasl.tpm.so`、`libtpms.so`、`libcrypto.so` 与许可证，缺装抛 `FeatureNotInstalledException`）。
- `runtime/tpm/rust`（`libasl.tpm.so`，同步 UniFFI + 内置单线程 Tokio）在 `<dataDir>/run/tpm/<hex16>/tpm` 暴露 P2P D-Bus `dev.asl.Tpm1`（`/dev/asl/Tpm`），通过 `TpmStateStore` 回调 Kotlin 持久化。

## 关键不变量与雷区

- **严格每容器独占进程**：`libtpms` 底层源自 TCG/MS TPM 2.0 参考实现并持有进程全局 C 静态变量，因此每个启用 `dev.asl.tpm=true` 的容器必须独占独立 `tpm:<containerId>` Employee，严禁同进程并发多实例。
- **TEE 静态加密与匿名/具名分离**：运行态经 `framework/foundation/kotlin/core` `KeyStoreEnvelope`（`AndroidKeyStore` 不可导出 `AES-256-GCM`，AAD 绑定 `<bucket>:<hex32>:<blob>`）原子写入 `<dataDir>/tpm/{c,n}/<hex32>/<blob>.bin`（`0600`）；匿名态 `c/` 随 `docker rm` 销毁，具名态 `n/`（`dev.asl.tpm.name`）跨容器保留。
- **热快照先验签后切换**：checkpoint/restore 覆盖 `PERMANENT + VOLATILE + SAVE_STATE`，经本机密钥 `asl.tpm.checkpoint.v1` 加密并随 `checkpoint.img` 原子落盘；恢复前必须先验签解密再调 `TPMLIB_SetState`，成功后立即按目标容器密钥落盘 `permall`。
