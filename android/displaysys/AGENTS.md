# displaysys 模块约定

本模块只依赖 `:arch`（以 `@AutoService(RoleFactory::class)` 注册命名子角色 `RoleKey("display")` 对应的 `DisplayRole`，参数为 `StringArgument`）与 `:winsys` 的声明产物 `androidRendererOutput`、`guestGraphicsOutput`（强制依赖，客体图形包缺失或为空时阻断构建），不依赖 `:core` 或 `:app`。移除 `:displaysys` 后，未开启 `dev.rosetta.display=true` 的容器与 Supervisor 保持原行为。

每个开启显示的容器由其 `SentryRole` 派生一个按 `display:<containerId>` 命名的独立 `DisplayRole` Worker 进程（`retainSelf = true`，随 `SentryRole.children()` 参与 Supervisor 重启领养与容器退出回收）。进程内运行：

- 硬件 EGL/GLES >= 3.2 启动探测（拒绝 SwiftShader 等软件实现，且不 `eglTerminate(EGL_DEFAULT_DISPLAY)`）；
- 嵌入式 Kumquat GPU 服务（复用 `magma-gpu` 线协议 + `stream_renderer_*` C ABI 与未修改的 `libgfxstream_backend.so`，监听 `<sockDir>/gpu`，并在客户端断连时按上下文回收残留资源）；
- `SOCK_SEQPACKET` 控制通道（Protobuf 契约唯一定义在 `proto/src/main/proto/rosetta/display/display.proto`，监听 `<sockDir>/control`），经宿主分配的 `memfd` + `SCM_RIGHTS` 提供 2D 零 UDS 拷贝上传，并将剪贴板/指针锁定/IME 事件经 `IDisplayListener` 转发给 UI；
- 基于 `ALooper` + `AChoreographer`（API 26）的按需 VSYNC 呈现线程（静态桌面零空闲唤醒，与 `attachSurface`/`detachSurface` 串行化，单层全屏直出免合成、多层经 `CompositorGl` 合成）；
- 非阻塞 `SOCK_SEQPACKET` 输入转发通道（监听 `<sockDir>/input`，转发 Linux `struct input_event` 批次）。

宿主 socket 目录按 `SHA-256(containerId)` 前 24 位十六进制确定性派生（`<filesDir>/display/<hash24>`），与 `core/pkg/engine/runtime.go` 保持一致，确保 `<dir>/{gpu,control,input}` 远小于 Linux 108 字节 `sun_path` 上限。目录本身不在 `close()` 删除，仅清理 socket 文件。

`librosetta_display.so` 构建后由 `audit-symbols.cmake.in` 逐符号核对全部动态导入均来自 Android API 26 stub 或 `libgfxstream_backend.so`。
