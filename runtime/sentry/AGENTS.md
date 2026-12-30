# runtime/sentry 模块约定

本文件覆盖容器内核域 `runtime/sentry/{go,kotlin}/`，与[仓库约定](../../AGENTS.md)及[框架约定](../../framework/AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。gVisor 子模块规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)。

## `platform/asl` 执行平台

- `runtime/sentry/go/pkg/sentry/platform/asl` 通过连续共享内存协议区与 `runtime/executor/rust` 协作；轮询/休眠按运行时测量自适应，不写死长自旋。
- 共享协议布局单源定义在 `contracts/abi/go/hosted/wire.go`（`//tools/hosted-abi` 生成 Rust 侧）；控制面走 `contracts/aidl/executor/aidl/com/github/asl/abi/executor/IExecutor.aidl` NDK Binder（薄 cgo 调 `BpExecutor`），中断与强杀走绑定线程/进程身份的信号 pipe。
- DBT 代码缓存一致性与整窗 `munmap` 清理归执行端，不新增内核通知或专用重置 RPC。

## Employee 边界、复用池与 Go/Kotlin 协作

- `runtime/sentry/kotlin`（`SentryService`，`retainSelf = true`，覆写 `enableDumpable = true` 允许 Release 读 `/proc/self/auxv`）内置 `usb/` 控制面与 `AndroidCaCertStore` 监听，**零 `runtime/*` 兄弟模块依赖**（经 `EmployeeFactory`/`ContainerDriverRegistry`/`HostFontImageRegistry` 编排）。
- `libasl.sentry.so` 严禁引入 Moby/BuildKit/Containerd 或外设实现依赖；组件槽位选择只在 Kotlin 做，Go/Rust 不理解槽位。
- 空闲 executor 复用池归属原 Sentry：自适应目标 `clamp(ceil(peak/2), 1, 8)`，45 s / 最热 90 s 两级淘汰；高频借还不写 Room、不调 Binder；最终退役必须等对应 `EmployeeControl` Binder 确认死亡后才回收共享内存区间。

## 运行期资产（EROFS）、VFS 与内存

- 容器挂载路径常量与 `dev.asl.*` 键定义在 `framework/container/go/mountspec`；业务层仅依赖 `runtime/sentry/go/assets` 抽象（零 `guest/` 或 `embedsrcs` 依赖，不按 GOOS/构建标签切换）。
- 16 KiB 无压缩 EROFS 均套 16 KiB ELF64 头存于 `lib/arm64-v8a/libasl.erofs.*.so`（绝不 `dlopen`，禁 `assets/**/*.erofs` 残留）；`SentryService` 进程内持 `AssetSlices.Pool` 交付切片 FD 供 `fsimpl/erofs` 直映（零 AppFuse，无 `DEFLATED` 分支，仅非对齐/映射受限时落盘 `cache/asset-fd/`）。
- `/mnt/asl` 建 `0555` `tmpfs` 骨架，按需懒挂特征 EROFS、`fsimpl/hostfonts`（零常驻 FD，**启用 `dev.asl.fonts` 的容器禁用 checkpoint/restore**）与原子热更新 CA 证书（**开启 `dev.asl.ca-certs=true` 时禁止 `spec.Mounts` 覆盖 `/mnt/asl/run/ssl` 的祖先或子路径**），装配完以 `SetMountReadOnly` 封口。
- 非 APK `standalone` 探针与测试经 `assets.NewMemory(...)` 注入内存 EROFS，但 **standalone 内存验证不能替代 Android 进程内真机 `AssetSlices` 验证**。
- VFS 薄适配 `fsimpl/decorfs` 直接封装 `framework/decorfs/`（rootfs/overlay 走 `Exclusive`，bind 走 `Shared`；无 Gofer/LISAFS 回退）。动态 `MemoryFile` 仅用普通 `memfd`，创建失败即报错，无文件降级。
- `runtime/sentry/kotlin` 原生交互优先公开 SDK，其次隐藏 API，直接调用 NDK 走 `framework/foundation/kotlin/core` 授权 JNA；内核原生能力在 Go 用 cgo 直调。
