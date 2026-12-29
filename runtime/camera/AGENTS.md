# runtime/camera 模块约定

本文件覆盖宿主相机扩展（`runtime/camera/rust/`、`runtime/camera/kotlin/`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。架构设计见 [docs/subsystems/media/camera.md](../../docs/subsystems/media/camera.md)。

## 模块边界

- `runtime/camera/kotlin`（包 `com.github.asl.sys.camera`，归属可选 `split_camera` Split APK，同包打包 `libasl.camera.so` 与 CameraX 1.7.0 两个 JNI `.so`）只依赖 `//framework/{foundation/kotlin,process/api}`、`//contracts/parcel/process`、`//framework/container/kotlin/driver`、同域 UniFFI 绑定 `:camera_uniffi` 与 CameraX 1.7.0（复用默认空令牌 `Binder`，零 `@BinderService` 依赖），**不依赖**任何其他 `runtime/*` 兄弟模块或 `//app`：
  - 以 `@AutoService(EmployeeFactory::class)` 注册按需共享顶层服务 `EmployeeType("camera")`（`CameraService`，继承 `ManagedSessionService`、`EmployeeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = 60.seconds)`，`retainSelf = true`），并以 `@AutoService(ContainerDriver::class)` 注册 `CameraDriver`（未装 `split_camera` 时请求 `dev.asl.camera=true` 抛出 `FeatureNotInstalledException`），监听 `<dataDir>/run/camera/camera`（P2P D-Bus `dev.asl.Camera1`）。
  - 以 `@AutoService(RuntimePermission::class)` 注册 `CameraPermission`（`id = "camera"`、`order = 400`、`Manifest.permission.CAMERA`），并在 `BUILD.bazel` 导出 `src/main/AndroidManifest.xml` 供 `base` 聚合权限。
  - 在 `BUILD.bazel` 通过 `service_fgs_types = {"com.github.asl.process.SupervisorService": ["camera"]}` 向 `SupervisorService` 贡献 `camera` 前台服务类型，且**必须保持 `enable_hilt = False`**，防止 Hilt 变换剥离 CameraX 1.7.0 的 16 KB 对齐 JNI 库（`libimage_processing_util_jni.so`、`libsurface_util_jni.so`）。
- `runtime/camera/rust`（Rust crate `asl-camera` -> `libasl.camera.so`，UniFFI 绑定包 `com.github.asl.sys.camera.bindings`）消费 `//framework/dbus`、`//contracts/dbus`、`//bindings/libyuv`（动态链接 `libyuv.so` 与 `libc++_shared.so`）、`//framework/media` 与 `//framework/ndk`，并通过 UniFFI 0.33 异步 foreign callback trait `CameraHost` 直调 Kotlin 启停流与活跃数变更通知（`ManagedSessionService.onClose()` 经 `CameraSessionHost.close()` 先在主线程解绑 CameraX 再调用 `NativeCameraSession.shutdown()` 释放 `Arc<dyn CameraHost>`）；所有 Android NDK / EGL / GLES / `libyuv` 调用均通过共享封装库完成，零手写 `extern "C"` 块。

## 关键不变量

- **启动零开相机**：`CameraService.openSession()` 仅通过 `CameraManager` 读取只读元数据并按 `BACK = 0`、`FRONT = 1`、`EXTERNAL = 2+` 严格排序缓存，绝不初始化 CameraX 或打开相机硬件；`ListCameras` 直接由 Rust 缓存应答。
- **权限与前台服务门禁**：首次 `StartStream` 必须通过实时 `CAMERA` 权限检查，并在 Android API 30+ 经 `EmployeeService.acquireForegroundService(FOREGROUND_SERVICE_TYPE_CAMERA)` 取得租约；拒绝或租约撤销立即返回 `-EACCES` 并经 `StreamError` 信号通知客体、`unbindAll()` 立即关闭相机（0 ms 熄灭绿色相机指示灯）。
- **多客户端扇出与双路径**：
  - 同 `(camera_index, mode)` 的并发客户端共享单一活跃 CameraX 用例（不重绑），末位客户端 `StopStream` 或断开时才触发 `CameraHost.stopStream` 并释放相机与 `OrientationEventListener`，同时在活跃流 `0 <-> >0` 跃迁时通知 `notifyIdleStateChanged()`。
  - **CPU 路径（`CAM_STREAM_MODE_CPU_MEMFD`）**：CameraX `ImageAnalysis`（`OUTPUT_IMAGE_FORMAT_YUV_420_888`、`STRATEGY_KEEP_ONLY_LATEST`、`setOutputImageRotationEnabled(false)`）零拷贝传入回卷后的 `DirectByteBuffer`，各订阅客户端使用各自的常驻 `CameraConvertScratch` 与一次性映射的密封 `memfd` 槽位经 `asl_libyuv::convert_android_yuv420_to_output` 直写 `NV12`/`YU12`/`YUYV`（零每帧堆分配与 `mmap`）。
  - **HW 零拷贝路径（`CAM_STREAM_MODE_HW_AHB`）**：Rust 侧为活跃流创建 `MediaImageReader`（`AIMAGE_FORMAT_PRIVATE`、`USAGE_GPU_SAMPLED_IMAGE`、`max_images = 4`）和仅在流活跃期存活的 `asl-cam-gl-*` 线程，经 `LibAndroid.nativeWindowToSurface` 绑定 CameraX `Preview`；当旋转/镜像/几何一致时直通源 `OwnedAImage` 缓冲，否则经 `EglBlitter::blit_ahb_to_ahb` 单遍写入 4 槽直立 `OwnedAhb` 池，并通过 `AhbPoolSender` 按独立 `lease_generation` 租给下游 Display/Encoder，`on_released` 回传的 `release_fence` 经 `merge_fences_or_wait` 合并回槽位后再允许复写。停流时先等待 Kotlin 完成 CameraX `unbind`/`unbindAll` 再析构 `MediaImageReader` 并广播 `unregister_buffer`。
