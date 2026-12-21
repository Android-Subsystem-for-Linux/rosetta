# runtime/tpm 模块约定

本文件覆盖宿主软件 TPM 2.0 扩展（`runtime/tpm/rust/`、`runtime/tpm/kotlin/`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。`libtpms` 原生绑定见 [bindings/AGENTS.md](../../bindings/AGENTS.md)，架构设计见 [docs/subsystems/devices/tpm.md](../../docs/subsystems/devices/tpm.md)。

## 模块边界

- `runtime/tpm/kotlin`（包 `com.github.asl.sys.tpm`，归属可选 `split_tpm` Split APK，同包打包 `libasl.tpm.so`、`libtpms.so`、`libcrypto.so` 与许可证）只依赖 `//framework/{foundation/kotlin,binder/runtime,process/runtime}`、`//contracts/parcel/process` 与 `//runtime/core/kotlin:driver_api`，同包持有 `TpmArguments`，以 `@AutoService(TradeFactory::class)` 注册命名子工种 `TradeKey("tpm")`（`TpmTrade`），并以 `@AutoService(ContainerDriver::class)` 注册 `TpmDriver`（承载容器启动与 `onContainerRemoved` 销毁清理，原 `contracts/parcel/tpm` 已淘汰），**不依赖** `//runtime/core/kotlin` 完整实现或 `//app`。未安装 `split_tpm` 时请求 `dev.asl.tpm=true` 抛出 `FeatureNotInstalledException`，未开启 vTPM 的容器与 Boss 保持原行为。
- `runtime/tpm/rust`（Rust，`libasl.tpm.so`）消费 `//framework/dbus`、`//contracts/dbus` 与 `//bindings/libtpms`（`libtpms.so` 动态链接 `libcrypto.so`，均纳入 Android API 29 与 16 KB 页对齐 ELF 审计），在 `<dataDir>/run/tpm/<hex16>/tpm` 暴露 P2P D-Bus 接口 `dev.asl.Tpm1`（`/dev/asl/Tpm`），使用同步 UniFFI 0.33（内部单线程 Tokio 承载 D-Bus 连接）向 Kotlin 暴露 `NativeTpmSession` 与 `TpmStateStore` 回调接口。

## 关键不变量

- `libtpms` 底层源自 TCG/MS TPM 2.0 参考实现，使用进程全局 C 静态变量，因此**每开启 `dev.asl.tpm=true` 的容器独占一个 `tpm:<containerId>` Employee 进程**，不得在同进程并发实例化多颗 TPM。
- 运行时持久态（`permall` 等）经 `//framework/foundation/kotlin` 的 `KeyStoreEnvelope`（`AndroidKeyStore` 硬件 TEE 不可导出 `AES-256-GCM`）加密后原子写入 `<dataDir>/tpm/{c,n}/<hex32>/<blob>.bin`（`0600`），AAD 绑定 `<bucket>:<hex32>:<blob>`；匿名态 `c/` 随 `docker rm` 清理，具名态 `n/`（`dev.asl.tpm.name`）跨容器重建复用。
- 热 checkpoint/restore 通过 `TPMLIB_GetState`/`TPMLIB_SetState` 覆盖 `PERMANENT + VOLATILE + SAVE_STATE`，经 `memfd` (`SCM_RIGHTS`) 在 Sentry 与 `TpmTrade` 间传输，并使用本机全局快照密钥 `asl.tpm.checkpoint.v1` 加密后随 `checkpoint.img` 单文件原子保存；恢复前必须先验签解密再切换 `libtpms` 状态，成功后立即以目标容器对应的 KeyStore 密钥落盘 `permall`。
