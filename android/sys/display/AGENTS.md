# sys/display 模块约定

本文件覆盖 `android/sys/display/`（Android 侧 Role 与输入桥）、`runtime/display/`（宿主 gfxstream 渲染与 Kumquat/控制面/VSYNC Rust 桥接）与 `guest/graphics/`（客体 Mesa、VirGL、MobileGlues 与 labwc/winsys 图形栈），与[仓库约定](../../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

`android/sys/display`（包 `com.github.rosetta.sys.display`）只依赖 `:worker:runtime`（以 `@AutoService(RoleFactory::class)` 注册命名子角色 `RoleKey("display")` 对应的 `DisplayRole`，参数为 `StringArgument`），并通过 `//bazel/bundle:android` 消费 Bazel 构建的宿主原生库（16 KB 页对齐的 `libgfxstream_backend.so`、`librosetta_display.so`）、UniFFI Kotlin 绑定以及拍平的客体图形资产（`assets/mnt/display/`、`assets/mnt/graphics/`），不依赖 `:sys:core` 或 `:app`。移除 `:sys:display` 后，未开启 `dev.rosetta.display=true` 的容器与 Supervisor 保持原行为。

每个开启显示的容器由其 `SentryRole` 派生一个按 `display:<containerId>` 命名的独立 `DisplayRole` Worker 进程（`retainSelf = true`，随 `SentryRole.children()` 参与 Supervisor 重启领养与容器退出回收）。进程内运行：

- 硬件 EGL/GLES >= 3.2 启动探测（拒绝 SwiftShader 等软件实现，且不 `eglTerminate(EGL_DEFAULT_DISPLAY)`）；
- 嵌入式 Kumquat GPU 服务（复用 `magma-gpu` 线协议 + `stream_renderer_*` C ABI 与未修改的 `libgfxstream_backend.so`，监听 `<sockDir>/gpu`，并在客户端断连时按上下文回收残留资源）；
- `SOCK_SEQPACKET` 控制通道（Protobuf 契约唯一定义在 `contracts/proto/rosetta/display/display.proto`，监听 `<sockDir>/control`），经宿主分配的 `memfd` + `SCM_RIGHTS` 提供 2D 零 UDS 拷贝上传，并将剪贴板/指针锁定/IME 事件经 `IDisplayListener` 转发给 UI；
- 基于 `ALooper` + `AChoreographer`（API 26）的按需 VSYNC 呈现线程（静态桌面零空闲唤醒，与 `attachSurface`/`detachSurface` 串行化，单层全屏直出免合成、多层经 `CompositorGl` 合成）；
- 非阻塞 `SOCK_SEQPACKET` 输入转发通道（监听 `<sockDir>/input`，转发 Linux `struct input_event` 批次）。

宿主 socket 目录按 `SHA-256(containerId)` 前 24 位十六进制确定性派生（`<filesDir>/display/<hash24>`），与 `runtime/sentry/pkg/engine/runtime.go` 保持一致，确保 `<dir>/{gpu,control,input}` 远小于 Linux 108 字节 `sun_path` 上限。目录本身不在 `close()` 删除，仅清理 socket 文件。

`libgfxstream_backend.so` 与 `librosetta_display.so` 均由 Bazel `elf_audit_test` 门禁（包含在 `bazel test //...`）逐项校验全部 `PT_LOAD` 段满足 16 KB 页对齐（`p_align >= 0x4000`）且动态导入符号全部落在 Android API 26 stub 或声明的同包库范围内。
