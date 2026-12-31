# framework 模块约定

本文件覆盖 `framework/` 全部跨领域通用框架，与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。外部原生库见 [bindings/AGENTS.md](../bindings/AGENTS.md)。

## 依赖边界与拆分

- 仅依赖 `contracts/` 与 `bindings/`，**严禁**反向依赖 `runtime/`、`guest/`、`devtools/`、`app/`。
- `framework/foundation/kotlin/` 平铺 4 子模块：`core`（`os/`、`split/`、`HexIds`、`IoUtils`，零 JNI）、`net`（零 JNI）、`io`（`AssetSlices`/`ApkErofsLocator`/`ErofsArchive`/`Elf64Inspector`/`ZipArchiveInspector`/`Shared*Channel`，绑 `foundation_uniffi`）与 `uds`（绑 `foundation_uniffi`）。
- ZIP/ELF64 与防符号链接校验统一在 `foundation/rust/jni` 复用 `zip`+`goblin`（零 `unsafe`），已删不可达 `DEFLATED` 分支（非 `ZIP_STORED` 抛 `IOException`）。JVM 单测需真实反射 `ProcessContext` 时，将 `//framework/foundation/kotlin/core:process_context_jvm_test_stub` 排在 `mockable_android_jar` 前。
- `framework/container/`（零 Go/Rust 运行库）单源定义 `dev.asl.*` 与短哈希目录（`go/mountspec`、`kotlin/driver` 零 KSP、`kotlin/control` 仅 `binder/ksp`），已删 `dev.gvisor.flag.allow-suid`。
- `framework/foundation/go/` 收口全仓 OS / Bionic / NDK Go 原语与 cgo 封装：`logcat`、`proctitle`、`statx`、`dirent`、`multinetwork`、`sysfonts`、`ifaddrs`；除 `framework/foundation/go/`、`framework/gobind/go` 与 `runtime/sentry/go/pkg/hosted/host` 外，由 `repo_layout_test`（`M4_GO_CGO_FORBIDDEN`）禁止其他 Go 库/测试开启 `cgo = True`。
- `framework/foundation/rust/` 平铺 3 子 crate：`core`（`asl_foundation`：`#[forbid(unsafe_code)]` 纯 `std` `sync` 与 Android Bionic `sys`——`device_api_level`/`read_system_property`/`current_thread_tid`/`purge_allocator_memory`，Linux/Guest 下零外部依赖）、`ndk`（`asl_ndk_compat`：图形/媒体 NDK、`egl/ahb_fence.rs`、`sync_file.rs`）与 `jni`（UniFFI 桥）；`framework/media` 导出 `EglBlitter`/`AhbEglImageCache` 与 testonly `MockAhbTransport`，已移除非 Linux 模拟层，Linux 单测标 `@platforms//os:linux`。

## `ProcessContext` 使用边界

- **应用**：进程级单例直取 `ProcessContext.application`；Split 资产/资源统一经 `ProcessContext.{openAsset,openAssetFd,withFreshResources,freshPackageContext}`，禁静态缓存 `Context` 或 `@SuppressLint("StaticFieldLeak")`。
- **禁用与防坑**：禁用于 `Application` 构造器、`attachBaseContext()`、`instantiateApplication()`；UI/Theme/Window/Dialog/WebView 须用对应 `Activity`/`View`；**`ProcessContext.freshPackageContext()` 返回的 `createPackageContext(pkg, 0)` 既非 `Application` 也不刷新 `ClassLoader`、无 `Activity` 主题/窗口，严禁替代 `Activity`/`Application` 传给 UI 或系统服务注册**；**禁绕过 `ProcessContext` 裸读 `application.assets`/`resources`**（可能滞后于运行期新装 Split APK）；单测 `ContextWrapper` 保留显式 `Context`。

## 进程、Binder、`gobind` 与存储网络

- `framework/process/` 拆 `api/` 与 `runtime/`；512 槽位由 `process_manifest.bzl` 生成。`EmployeeService` 默认 `enableDumpable = false`（仅 Go Employee 覆写 `true`）；`terminate()` 直调 `killProcess` 不走 `onDestroy()`，资源必在 `onClose()` 释放。**`EmployeeTree.recover()` 解码出生参数前必先调 `EmployeeStore.purgeUnknownTypes()` 清已卸载 Split 残留的未知 `EmployeeType` 并 `pruneSlotHandoffs()` 清孤儿槽位文件防启动崩环**。
- **Binder 与 `BinderDiscovery`**：生产 `@BinderService` 禁 `runBlocking`；`Parcelable` 不落盘。`BinderDiscovery` 的 `QUERY` 经 `goAsync()` 切 `Dispatchers.IO` 回调（**绝不阻塞共享 `QueuedWork.handler`**），`DiscoveryStore` **入桶严禁用户态远端 RPC**（仅调内核 Binder `isBinderAlive`/`linkToDeath`/`unlinkToDeath` ioctl，权威 `interfaceDescriptor` 校验在调用协程执行）。
- **`gobind` 传输、零拷贝与取消契约**：单进程只载一个 Go `.so`（`GoRuntime.load`）；纯单向 10 符号 JNA（零反向 `Callback` / `gobind-cb` 线程），Go 无界队列 + 合并 `eventfd2` 经 64 KiB 共享缓冲批量 drain，Kotlin 唯一路径直挂 `QueuedWork.queue`（零新增线程，单轮上限 4 批，严禁在 `QueuedWork` 执行用户回调；队列抽空须在持 `qMu` 时清零 fd 防 LT 漏唤醒）；`//gobind:owned`（`OwnedNativeBuffer`）支持同步/异步双向零拷贝（入参引用计数保活、返回 `runtime.Pinner` + `PinOwnedReturn` 别名防 UAF + `SystemCleaner` 兜底）；空切片严格映射为非空 `ByteArray(0)`；`awaitGoCall`/`awaitGoCallOwned` 与 Go→Kotlin `suspend` 回调不在入场前因预取消短路，同步/异步回调均派至 `Dispatchers.IO`（异步 `CoroutineStart.ATOMIC` 保 `adoptFd` 与 `finally`）；**无 `error` 返回值的同步 Kotlin 回调抛异常时在 Go 侧显式 `panic` 传播**；取消竞态 Go 优先保成功值防 FD 泄漏，Kotlin `onCancelValue = { it.close() }` 兜底释放句柄与 `OwnedNativeBuffer`。
- **`decorfs`**（零 gVisor 依赖）：256 桶 `AFM2` v3（64/128 B 双副本槽，`Gen u32` + 32-bit CRC32C、`int32(g1-g0)>0` 防回绕）；l2s 首转写双 `fsync` `decorfs/l2s.intent` 由 Scrub 恢复；属性绑 `(dev, ino)` 不含 `container_id`。
- **`netstack`**：`netring`（`memfd`+`eventfd`）与纯 Go `gateway`（`tcpip` + `framework/foundation/go/multinetwork`）。
