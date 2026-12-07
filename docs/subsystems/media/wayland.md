# Wayland 协议与桌面接入

[文档目录](../../README.md) · [图形与媒体架构](architecture.md) · [渲染栈](rendering.md) · [真机性能与开销](../../results/graphics-and-desktop.md) · [术语表](../../guide/glossary.md)

**宿主 `DisplayRole` 内置纯 Rust 标准 Wayland Server（`runtime/display/native/src/wayland/`，基于 `wayland-server`、`wayland-protocols*`、`calloop` 与 `kbvm`，无宿主 C `libwayland` 或 `wlroots` 依赖），对外发布 28 项现代 Wayland 全局协议、零废弃协议，支持单应用直连、未修改第三方嵌套合成器与 `Xwayland`。** 整体分层与硬件呈现见 [图形与媒体架构](architecture.md)。

## 已发布协议清单

所有全局接口在 `CompositorState::register_globals`（`runtime/display/native/src/wayland/state.rs`）统一注册，不包含任何已废弃协议（例如 `zwp_linux_explicit_synchronization_v1`、`wl_shell`、`zxdg_shell_v6`）：

| 类别 | 全局接口 | 版本 | 职责与实现要点 |
| --- | --- | ---: | --- |
| 核心合成 | `wl_compositor` | 6 | 表面双缓冲状态、缓冲缩放/变换、`preferred_buffer_scale`/`transform`、区域 |
| 核心合成 | `wl_subcompositor` | 1 | `wl_subsurface` 同步/异步模式、相对定位、父表面提交时原子生效与递归冲刷 |
| 核心缓冲 | `wl_shm` | 1 | `ARGB8888`/`XRGB8888`/`ABGR8888`/`XBGR8888`，`F_SEAL_SHRINK` 安全只读 `mmap` 与未加封 FD `pread` |
| 核心缓冲 | `zwp_linux_dmabuf_v1` | 4 | 硬件探测 9 种 AHB 格式（8/10/16-bit RGB + `NV12`/`P010`），v3 modifier 与 v4 双 Tranche 反馈表 |
| 核心缓冲 | `wp_single_pixel_buffer_manager_v1` | 1 | 零分配单像素纯色层（`ROSETTA_COMPOSE_SOLID_COLOR`） |
| 显式同步 | `wp_linux_drm_syncobj_manager_v1` | 1 | 全链路 Linux DRM timeline 同步，异步 FIFO acquire 等待与硬件 release `sync_file` 通知 |
| 显示与几何 | `wl_output` | 4 | 动态输出名 `ASL-1`，上报 Android `Display.Mode` 真实分辨率、刷新率与物理尺寸（mm） |
| 显示与几何 | `zxdg_output_manager_v1` | 3 | 逻辑输出几何与名称，供 GTK/Qt/wlroots 准确计算窗口与缩放 |
| 显示与几何 | `wp_viewporter` | 1 | 亚像素源裁剪与目标缩放（供视频播放、高清缩放与嵌套合成器使用） |
| 显示与几何 | `wp_fractional_scale_manager_v1` | 1 | 120 分度分数缩放因子（跟随 Android 密度与视口缩放动态广播） |
| 呈现控制 | `wp_presentation` | 1 | 真实 `ASurfaceTransactionStats_getLatchTime` / VSYNC 上屏时间戳与 `presented`/`discarded` 反馈 |
| 呈现控制 | `wp_fifo_manager_v1` | 1 | FIFO 呈现屏障，按屏幕刷新节拍限制客户端提前队列堆积 |
| 呈现控制 | `wp_tearing_control_manager_v1` | 1 | 记录表面 `allow_tearing` 异步呈现偏好标记 |
| 色彩管理 | `wp_color_manager_v1` | 1 | 映射 sRGB / Display-P3 / BT.2020 PQ / BT.2020 HLG / scRGB 线性色彩空间到 Android `ADataSpace` |
| 窗口管理 | `xdg_wm_base` | 6 | `xdg_surface` / `xdg_toplevel` / `xdg_popup`（含定位器翻转/滑动与重定位）、全屏/最大化/标题状态 |
| 窗口管理 | `xdg_activation_v1` | 1 | 跨窗口激活令牌分发与焦点切换 |
| 窗口管理 | `zwlr_layer_shell_v1` | 4 | 桌面面板/壁纸/浮层（`Background`/`Bottom`/`Top`/`Overlay` 四层及独占边距） |
| 窗口管理 | `zxdg_decoration_manager_v1` | 1 | 协商客户端装饰（CSD），避免无装饰宿主的标题栏缺失 |
| 输入与光标 | `wl_seat` | 9 | 指针、键盘（`kbvm` 编译标准美式键位图，通过密封 memfd 下发）与 10 点多点触控 |
| 输入与光标 | `wp_cursor_shape_manager_v1` | 1 | 标准指针形状请求，与客户端光标表面及默认 24×24 硬件光标协同 |
| 输入与光标 | `zwp_relative_pointer_manager_v1` | 1 | Android `requestPointerCapture` 相对鼠标位移投递（适配 3D 游戏与远程桌面） |
| 输入与光标 | `zwp_pointer_constraints_v1` | 1 | 指针锁定与区域限制，双向联动 Android 侧捕获状态 |
| 输入与光标 | `zwp_pointer_gestures_v1` | 3 | 触控板双指/多指滑动（swipe）、捏合缩放（pinch）与按住（hold）手势 |
| 输入与光标 | `zwp_idle_inhibit_manager_v1` | 1 | 视频播放/全屏游戏抑制锁屏，经 UniFFI 回调联动 Android `KEEP_SCREEN_ON` |
| 输入法 | `zwp_text_input_manager_v3` | 1 | 双向联动 Android `DisplayInputConnection`（中/英/Emoji 预编辑、提交与光标矩形定位） |
| 剪贴板与拖放 | `wl_data_device_manager` | 3 | 客户端间剪贴板、拖放图标表面（`DragIcon`）及 Android 系统剪贴板双向桥接 |
| 剪贴板与拖放 | `zwlr_data_control_manager_v1` | 2 | 供 `wl-copy` / `wl-paste` 等无窗口 CLI 工具访问系统剪贴板 |
| 剪贴板与拖放 | `ext_data_control_manager_v1` | 1 | 标准上游无窗口剪贴板控制协议 |

## 缓冲、子表面与同步生命周期

### 1. `wl_shm` 2D 缓冲

- 客户端调用 `wl_shm.create_pool` 时，服务端检查 `F_SEAL_SHRINK` 与 `st_size`：已加封池建立只读 `MAP_SHARED` 映射，未加封池拒绝 `mmap` 以彻底杜绝客体 `ftruncate` 引发宿主 `SIGBUS`；
- `wl_surface.commit` 调用 `apply_shm_buffer`（`runtime/display/native/src/wayland/shm_upload.rs`）将脏区直接流写进每表面惰性 3 槽 `AHardwareBuffer`（默认 2 槽，前两槽同时被 `displayed_cbs` / `in_flight` 占用时按需分配第 3 槽）后立即发送 `wl_buffer.release`；
- 表面销毁或尺寸/格式变化时，所有已分配槽位句柄进入 `deferred_close_cbs`，确保仅在 HWC 扫描输出与 in-flight 帧完全退出后才释放 AHB。

### 2. `zwp_linux_dmabuf_v1` 3D 与视频缓冲

- 启动时 `probe_dmabuf_formats` 直接调用 `AHardwareBuffer_isSupported`（API 29+）探测 9 种格式（`ABGR8888`/`XBGR8888`/`ARGB8888`/`XRGB8888`/`ABGR2101010`/`XBGR2101010`/`ABGR16161616F`/`NV12`/`P010`），以密封 memfd 构造 v4 反馈格式表，区分 **Tranche 0（带 `SCANOUT` 标志的 `DRM_FORMAT_MOD_INVALID` 硬件压缩/平铺扫描输出）** 与 **Tranche 1（线性回退）**；
- 客体传入的 DMA-BUF FD 经 `GpuRegistry` 按 `(st_dev, st_ino)` 查得对应的 gfxstream 3D `ColorBuffer` 句柄或 `VideoFrameStore` 视频帧句柄，并对句柄增加引用计数直至客户端销毁 `wl_buffer` 且屏幕扫描释放；
- 同步提交严格遵循 `wp_linux_drm_syncobj_v1` 规范校验（例如未附着缓冲不得携带同步点、携带 acquire 点必须同时携带缓冲），违规时按协议发出错误码。

### 3. `wl_subsurface` 层次树

- `wl_subsurface` 默认处于同步（`synchronized`）模式，或由任意同步祖先传递同步状态；同步子表面的提交先缓存到 `cached_commits`，随父表面下一次提交按 FIFO 顺序与 `place_above`/`place_below`/`set_position` 一起原子生效；
- 设为异步（`desynchronized`）的子表面独立立即提交（适配视频播放器内嵌硬件解码覆盖层）。

## 三种运行形态

在开启 `--label dev.rosetta.display=true` 的容器内，无需任何补丁或手动环境变量，支持三类窗口形态：

1. **单 Wayland 2D/3D 应用直连**：直接执行 `foot`、`glmark2-es2-wayland`、`glmark2-wayland`、`vkcube-wayland`、`mpv --hwdec=vaapi --vo=dmabuf-wayland` 等程序；也可用 `/mnt/asl/opt/graphics/bin/asl-desktop-session <cmd>` 自动设置 `GDK_BACKEND=wayland`、`QT_QPA_PLATFORM=wayland`、`SDL_VIDEODRIVER=wayland` 并拉起 `dbus-run-session`。
2. **未修改第三方嵌套 Wayland 合成器/桌面**：通过发行版包管理器安装 `labwc`、`weston`、`sway`、`kwin_wayland` 或 `mutter`，以其原生 Wayland 后端直连宿主 `wayland-0`（由于 `/mnt/asl/run/xdg/wayland-0.lock` 已被 Sentry 独占锁定，嵌套合成器自动监听 `wayland-1`），例如：
   ```sh
   WLR_BACKENDS=wayland WLR_RENDERER=gles2 WLR_WL_OUTPUTS=1 labwc
   ```
   嵌套桌面内可并发运行 `swaybg`、`waybar`、2D 应用、GLES/桌面 GL 应用、硬件 Vulkan 应用与硬件解码视频播放器，跨客户端经 `EGL_EXT_image_dma_buf_import` 零拷贝合成。
3. **标准 `Xwayland`**：直接启动 `Xwayland` 或在 `labwc` 等桌面内启用 rootless `Xwayland`，运行传统 X11 应用（支持 GLX 与 Vulkan X11/XCB DRI3 WSI）。无论是 Mesa Zink（Vulkan 1.2+）还是 MobileGlues 桌面 GL（已通过 `3rdparty/mobileglues` 补全 `GL_OES_EGL_image`、传统 GLSL 1.10–1.30/compatibility 到 `#version 330` 核心降级与原始着色器源码查询），均原生开启 `glamor` 硬件加速，无需回退软件光栅。
