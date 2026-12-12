# Wayland 协议与桌面接入

[文档目录](../../README.md) · [图形与媒体架构](architecture.md) · [渲染栈](rendering.md) · [真机性能与开销](../../results/graphics-and-desktop.md) · [术语表](../../guide/glossary.md)

**宿主 `DisplayRole` 内置基于上游 Smithay `wayland_frontend` 的标准 Wayland Server 与轻量级浮动/平铺窗口管理器（`runtime/display/native/src/wayland/`），对外发布 32 项现代 Wayland 全局协议且零废弃协议。** 服务端仅启用 Smithay 协议前端（不拉入 `drm`/`gbm`/`libinput`/`libseat`/`glow`/`ash` 等桌面 Linux 后端），搭配独立共享库 `libxkbcommon.so`（1.13.3）、`calloop`、`tiny-skia` 与 `fontdue`，无宿主 C `libwayland` 或 `wlroots` 依赖，支持直连多窗口桌面、无根 X11 与第三方嵌套合成器三种形态。整体分层与硬件呈现见 [图形与媒体架构](architecture.md)。

```mermaid
flowchart TB
    subgraph Modes["容器内三种桌面接入形态"]
        M1["1. 直连多窗口桌面（默认）<br/>swaybg · waybar · 原生 Wayland 应用"]
        M2["2. 无根 X11（--xwayland）<br/>xwayland-satellite v0.8.3 + Xwayland"]
        M3["3. 第三方嵌套合成器（可选）<br/>labwc / weston / sway（顺延 wayland-1）"]
    end
    subgraph Server["宿主 Wayland Server（wayland-0，32 项现代协议）"]
        SM["Smithay wayland_frontend（26 项通用协议）<br/>合成 · xdg-shell · layer-shell · 输入/IME · 剪贴板"]
        CU["Android 自研数据面（6 项 Dispatch2）<br/>wl_shm · linux-dmabuf · drm-syncobj · tearing · color · wlr-foreign-toplevel"]
        WM["内置浮动/平铺 WM · 纯 Rust SSD 标题栏 · 全屏遮挡剔除"]
        SM & CU --> WM
    end
    M1 & M2 & M3 -->|"AF_UNIX wayland-0"| SM & CU
    WM --> PRES["Tier 1 ASurfaceControl（≤8 层 HWC）<br/>Tier 2 NativeEglPresenter"]
```

## 已发布协议清单

所有全局接口在 `CompositorState::new` / `register_custom_globals`（`runtime/display/native/src/wayland/state.rs`）统一注册，不包含任何已废弃协议（例如 `zwp_linux_explicit_synchronization_v1`、`wl_shell`、`zxdg_shell_v6`）。其中 **26 项通用协议交由 Smithay `wayland_frontend` 托管**，**6 项 Android 专属数据面与扩展协议保留自研 `Dispatch2` 实现**（`wl_shm` 禁止使用 Smithay 内置 `ShmState` 以避免其全局 `SIGBUS` 处理器与 Android ART `libsigchain` 冲突）：

| 类别 | 全局接口 | 版本 | 归属 | 职责与实现要点 |
| --- | --- | ---: | --- | --- |
| 核心合成 | `wl_compositor` | 6 | Smithay | 表面双缓冲状态、缓冲缩放/变换、`preferred_buffer_scale`/`transform`、区域与提交事务闸门 |
| 核心合成 | `wl_subcompositor` | 1 | Smithay | `wl_subsurface` 同步/异步模式、相对定位、父表面提交时原子生效与递归冲刷 |
| 核心缓冲 | `wl_shm` | 1 | 自研 | `ARGB8888`/`XRGB8888`/`ABGR8888`/`XBGR8888`，`F_SEAL_SHRINK` 安全只读 `mmap` + 未加封 FD `pread` 直写 3 槽 `Native2dStore` AHB |
| 核心缓冲 | `zwp_linux_dmabuf_v1` | 4 | 自研 | 硬件探测 9 种 AHB 格式（8/10/16-bit RGB + `NV12`/`P010`），v3 modifier、v4 双 Tranche 反馈表与 `(st_dev, st_ino) -> GpuRegistry` 零拷贝映射 |
| 核心缓冲 | `wp_single_pixel_buffer_manager_v1` | 1 | Smithay | 零分配单像素纯色层（`ROSETTA_COMPOSE_SOLID_COLOR`） |
| 显式同步 | `wp_linux_drm_syncobj_manager_v1` | 1 | 自研 | Kumquat `SyncobjRegistry` + Android `sync_file` 时间轴，经 `add_pre_commit_hook` + `SyncobjBlocker` 挂入 Smithay 事务管线 |
| 显示与几何 | `wl_output` | 4 | Smithay | 动态输出名 `ASL-1`，上报 Android `Display.Mode` 真实分辨率、刷新率与物理尺寸（mm） |
| 显示与几何 | `zxdg_output_manager_v1` | 3 | Smithay | 逻辑输出几何与名称，供 GTK/Qt/wlroots 准确计算窗口与缩放 |
| 显示与几何 | `wp_viewporter` | 1 | Smithay | 亚像素源裁剪与目标缩放（供视频播放、高清缩放与嵌套合成器使用） |
| 显示与几何 | `wp_fractional_scale_manager_v1` | 1 | Smithay | 120 分度分数缩放因子（跟随 Android 密度与视口缩放动态广播） |
| 呈现控制 | `wp_presentation` | 1 | Smithay | 真实 `ASurfaceTransactionStats_getLatchTime` / VSYNC 上屏时间戳与 `presented`/`discarded` 反馈 |
| 呈现控制 | `wp_fifo_manager_v1` | 1 | Smithay | 托管 `FifoBarrierCachedState` 屏障，按 `InFlightFrame` 精确绑定并在 `Submitted`/`Presented`/隐藏时解锁 |
| 呈现控制 | `wp_tearing_control_manager_v1` | 1 | 自研 | 上游 Smithay 尚未提供；记录双缓冲 `TearingCachedState` 透传 `ROSETTA_LAYER_FLAG_ALLOW_TEARING` |
| 色彩管理 | `wp_color_manager_v1` | 1 | 自研 | 上游 Smithay 尚未提供；映射 sRGB / Display-P3 / BT.2020 PQ / BT.2020 HLG / scRGB 线性色彩空间与 HDR10 静态元数据到 Android `ADataSpace` |
| 窗口管理 | `xdg_wm_base` | 6 | Smithay | `xdg_surface`（双缓冲 `set_window_geometry` 阴影边距映射）/ `xdg_toplevel`（居中/层叠浮动、最大化、全屏、左右平铺、`configure_bounds`、`wm_capabilities`、`ack_configure` 对边锚定缩放）/ `xdg_popup`（定位器翻转/滑动与重定位） |
| 窗口管理 | `xdg_activation_v1` | 1 | Smithay | 跨窗口激活令牌分发与焦点切换 |
| 窗口管理 | `zwlr_layer_shell_v1` | 4 | Smithay | 桌面面板/壁纸/浮层（`Background`/`Bottom`/`Top`/`Overlay` 四层及独占边距；活动全屏窗口置于 `Top` 之上、`Overlay` 之下） |
| 窗口管理 | `zxdg_decoration_manager_v1` | 1 | Smithay | 三态装饰协商：未绑定与显式 `ClientSide` 保持 CSD（无双重标题栏）；`ServerSide`/未指定启用宿主纯 Rust SSD 标题栏，全屏与对象销毁时自动清理 |
| 窗口管理 | `xdg_wm_dialog_v1` | 1 | Smithay | 模态对话框标记，点击父窗口时自动将键盘焦点重定向至顶层模态子窗口 |
| 窗口管理 | `zwlr_foreign_toplevel_manager_v1` | 3 | 自研 | 上游 Smithay 未提供；向 `waybar`（`wlr/taskbar`）等面板实时广播窗口标题、`app_id`、状态与输出，并响应远程激活/最小化/最大化/全屏/关闭请求 |
| 窗口管理 | `ext_foreign_toplevel_list_v1` | 1 | Smithay | 标准上游顶层窗口只读列表与稳定 `asl-tl-<id>` `identifier` 广播 |
| 输入与光标 | `wl_seat` | 9 | Smithay | 指针、键盘（动态链接 `libxkbcommon.so` 1.13.3 编译内嵌 `keymap_us.xkb`，经密封/匿名 memfd 下发）与 10 点多点触控 |
| 输入与光标 | `wp_cursor_shape_manager_v1` | 1 | Smithay | 标准指针形状请求，与客户端光标表面及默认 24×24 硬件光标协同 |
| 输入与光标 | `zwp_relative_pointer_manager_v1` | 1 | Smithay | Android `requestPointerCapture` 相对鼠标位移投递（适配 3D 游戏与远程桌面） |
| 输入与光标 | `zwp_pointer_constraints_v1` | 1 | Smithay | 指针锁定与区域限制，经 `PointerConstraintsHandler` 双向联动 Android 侧捕获状态 |
| 输入与光标 | `zwp_pointer_gestures_v1` | 3 | Smithay | 触控板双指/多指滑动（swipe）、捏合缩放（pinch）与按住（hold）手势 |
| 输入与光标 | `zwp_idle_inhibit_manager_v1` | 1 | Smithay | 视频播放/全屏游戏抑制锁屏，经 UniFFI 回调联动 Android `KEEP_SCREEN_ON` |
| 输入法 | `zwp_text_input_manager_v3` | 1 | Smithay | 双向联动 Android `DisplayInputConnection`（中/英/Emoji 预编辑、提交与光标矩形定位） |
| 剪贴板与拖放 | `wl_data_device_manager` | 3 | Smithay | 客户端间剪贴板（含源退出缓存兜底）、`DnDGrab` 拖放图标表面及 Android 系统剪贴板非阻塞 `calloop` 双向桥接 |
| 剪贴板与拖放 | `zwp_primary_selection_device_manager_v1` | 1 | Smithay | 中键 Primary Selection 选区同步，供终端与 `xwayland-satellite` X11 互操作 |
| 剪贴板与拖放 | `zwlr_data_control_manager_v1` | 2 | Smithay | 供 `wl-copy` / `wl-paste` 等无窗口 CLI 工具访问系统剪贴板 |
| 剪贴板与拖放 | `ext_data_control_manager_v1` | 1 | Smithay | 标准上游无窗口剪贴板控制协议 |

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

- `wl_subsurface` 的同步/异步事务缓冲与层级排序（`place_above`/`place_below`/`set_position`）由 Smithay `wl_subcompositor` 统一管理；同步子表面的提交随父表面下一次（含 `SyncobjBlocker` / `wp_fifo_v1` 解锁后的）提交原子生效；
- 设为异步（`desynchronized`）的子表面独立立即提交（适配视频播放器内嵌硬件解码覆盖层）。

## 内置窗口管理器、纯 Rust SSD 与遮挡剔除

宿主 `DisplayRole` 原生提供现代轻量级浮动/平铺窗口管理器（`wayland/{shell,shell_handlers,wm,layout,grab,grab_handlers,ssd,ssd_render,scene,cursor}.rs`），基于 Smithay `XdgShellHandler`/`WlrLayerShellHandler`/`PointerGrab`/`TouchGrab` 实现，无需客体嵌套合成器即可直接管理多窗口桌面：

- **初始放置与显示适配**：新顶层窗口首次映射按默认浮动模式启动（`configure(0, 0, [Activated])`），首窗在可用区（扣除 `zwlr_layer_shell_v1` 独占边距）居中，后续浮动窗口按 `(+32, +32)` 步进层叠，子窗口居中对齐父窗口；显示分辨率或横竖屏切换时自动将浮动窗口拉回可用区内，窗口移出屏幕边界由呈现层按源裁剪比例裁切（覆盖全部 8 种 `ROSETTA_TRANSFORM_*`）。
- **交互移动、缩放与快捷键**：支持 `xdg_toplevel.{move,resize}` 鼠标/单指触控拖拽、SSD 标题栏拖拽/双击最大化/8 dp 隐形外缘缩放、拖离最大化自动恢复、以及 `ack_configure` 对边锚定（上/左边缩放零抖动）。内置全局快捷键：`Alt+F4` 关闭、`Alt+Tab` 轮换焦点并唤醒最小化窗口、`Super+Left/Right` 左右分屏、`Super+Up`/`Alt+F10` 最大化切换、`Super+Down` 还原/最小化、`F11`/`Alt+F11` 全屏切换、`Alt+左键拖拽` 移动、`Alt+右键拖拽` 四象限缩放。
- **三态 SSD 标题栏**：仅对绑定 `zxdg_decoration_manager_v1` 且非显式 `ClientSide` 的非全屏窗口绘制 32 dp 宿主标题栏（`tiny-skia 0.12` 矢量绘制 + `fontdue 0.9` 惰性字形栅格化），GTK4/Firefox/Electron 等 CSD 应用零双重标题栏。每窗口缓存 1 个 `Native2dStore` AHB 层，标题/尺寸/焦点/悬停未变时 0% CPU 重绘。
- **单一来源 HarmonyOS Sans 字体**：官方原版字体单份打包于 APK `assets/mnt/opt/graphics/share/fonts/harmonyos-sans/`，四端共享：
  - Android Compose UI 与 Arcane WebUI（`/__rosetta_fonts/`）；
  - 宿主 SSD 标题栏经通用 Manifest `<meta-data>` 接收 APK 文件偏移切片，先惰性载入 143 KB 拉丁字库，遇缺字再按需加载 CJK 字库；
  - 客体桌面由 `asl-desktop-session` 自动软链至 `~/.local/share/fonts/asl-harmonyos-sans` 供 Fontconfig 发现。
- **全屏 Z-Order 与遮挡剔除**：活动全屏窗口置于 `Layer::Top`（如 `waybar`）之上、`Layer::Overlay` 之下并附黑色底板。场景提交前由 `viewport::cull_occluded_layers` 自顶向下执行不透明矩形遮挡剔除：即便壁纸、状态栏与后台窗口存活，不透明全屏 3D/视频应用仍坍缩为单层 Tier 1 `RosettaLayer-0`（`ROSETTA_LAYER_FLAG_DIRECT_SCANOUT`）；带 alpha 的全屏 3D 应用（如未设 `opaque_region` 的 `ABGR8888` EGL 窗口）同样停留在 Tier 1 HWC `DEVICE` 直出，不回落 `RosettaFallback` GPU 合成。

## 三种运行形态

在开启 `--label dev.rosetta.display=true` 的容器内，无需任何补丁或手动环境变量，支持三类运行形态：

1. **直连多窗口桌面（推荐默认，零嵌套合成器）**：所有 2D/3D Wayland 客户端（`swaybg`、`waybar`、`foot`、`glmark2-es2-wayland`、`vkcube-wayland`、`mpv --hwdec=vaapi --vo=dmabuf-wayland` 等）直接连向宿主 `wayland-0`，每个窗口直接映射 Android `ASurfaceControl` 硬件 Overlay（`Native2dStore` 零拷 2D + `DMA-BUF` 零拷 3D/视频），消除嵌套 `wlroots` 的每帧 8 MiB `glTexSubImage2D` 纹理上传与双倍 IPC 开销。可用 `/mnt/asl/opt/graphics/bin/asl-desktop-session <cmd>` 自动设置 `GDK_BACKEND=wayland`、`QT_QPA_PLATFORM=wayland`、`SDL_VIDEODRIVER=wayland`、Fontconfig HarmonyOS Sans 符号链接与 `dbus-run-session`。
2. **直连无根 X11（`asl-desktop-session --xwayland`）**：容器内已安装 `Xwayland` 时，传入 `--xwayland` 会启动随包内置的原版零补丁 `/mnt/asl/opt/graphics/bin/xwayland-satellite`（`v0.8.3`，MPL-2.0），按需托管 `Xwayland -rootless` 并导出 `DISPLAY=:<n>`；每个 X11 顶层窗口、弹出菜单与剪贴板/Primary Selection 直接桥接为宿主 Wayland 窗口并获得宿主 SSD 标题栏与窗口管理能力（退出时自动清理）。
3. **未修改第三方嵌套 Wayland 合成器/桌面（可选兼容）**：仍支持通过发行版包管理器安装 `labwc`、`weston`、`sway`、`kwin_wayland` 或 `mutter` 以原生 Wayland 后端接入宿主 `wayland-0`（由于 `/mnt/asl/run/xdg/wayland-0.lock` 已被 Sentry 独占锁定，嵌套合成器自动监听 `wayland-1`），例如：
   ```sh
   WLR_BACKENDS=wayland WLR_RENDERER=gles2 WLR_WL_OUTPUTS=1 labwc
   ```
   嵌套桌面与独立 `Xwayland` 均原生支持 `glamor` 硬件加速（无论是 Mesa Zink 还是补齐 `GL_OES_EGL_image` 与 GLSL 降级的 MobileGlues）。
