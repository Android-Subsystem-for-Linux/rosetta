# runtime/camera 模块约定

本文件覆盖宿主相机扩展 `runtime/camera/{kotlin,rust}/`，与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。架构设计见 [docs/subsystems/media/camera.md](../../docs/subsystems/media/camera.md)。

## 模块边界与构建红线

- `runtime/camera/kotlin` 仅依赖 `framework/{foundation/kotlin/core,process/api,container/kotlin/driver}`、`contracts/parcel/process`、同域 `:camera_uniffi` 与 CameraX 1.7.0（复用空令牌 `Binder`，零 `@BinderService`、零兄弟 `runtime/*`、零 `//app`）；归属可选 `split_camera`（缺装抛 `FeatureNotInstalledException`）。
- **`enable_hilt = False` 不可更改**：`runtime/camera/kotlin/BUILD.bazel` 必须保持 `enable_hilt = False`，否则 Hilt 变换会剥离 CameraX 1.7.0 的 16 KiB 对齐 JNI 库（`libimage_processing_util_jni.so`、`libsurface_util_jni.so`）。
- `CameraService` 为按需共享单例（`SharedSingleton(idleTimeout = 60s)`、`retainSelf = true`），监听 `<dataDir>/run/camera/camera`（P2P D-Bus `dev.asl.Camera1`）；`onClose()` 须先在主线程解绑 CameraX 再调 `NativeCameraSession.shutdown()` 释放 `Arc<dyn CameraHost>`。
- Rust 侧零手写 `extern "C"`，跨进程测试复用 `asl_media::ahb_pool::MockAhbTransport`。

## 关键不变量与雷区

- **启动零开相机**：`openSession()` 仅通过 `CameraManager` 读取只读元数据并严格按主 `BACK=0`、主 `FRONT=1`、辅助与 `EXTERNAL=2+` 排序缓存，绝不初始化 CameraX 或打开相机硬件；`ListCameras` 由 Rust 缓存直接应答。
- **权限、FGS 与 0 ms 熄灯**：首次 `StartStream` 实时校验 `CAMERA` 权限并在 API 30+ 向 `SupervisorService` 租借 `camera` FGS；拒绝或撤销立即返回 `-EACCES`、发 `StreamError` 并 `unbindAll()`（0 ms 熄灭系统绿点）。
- **多客户端扇出与双路径**：同 `(camera_index, mode)` 共享单一 CameraX 用例（末位断开才停流）；`CPU_MEMFD` 路径零每帧堆分配/mmap（常驻 `CameraConvertScratch` + 一次性密封 `memfd`）；`HW_AHB` 路径停流时**必须先等 Kotlin 完成 CameraX `unbind`/`unbindAll`** 再析构 `MediaImageReader` 并广播 `unregister_buffer`。
