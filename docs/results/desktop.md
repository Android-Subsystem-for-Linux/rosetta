# 原生 Linux 桌面与重负载应用长稳实测

[文档目录](../README.md) · [图形架构](../subsystems/graphics/architecture.md) · [桌面集成与代理](../subsystems/graphics/desktop-integration.md) · [GPU 基准](gpu.md) · [硬件编解码实测](codec.md) · [术语表](../guide/glossary.md)

**在 Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Android 14，1080×2400 @ 120 Hz，`rosetta-release.apk`）上，未修改 Phosh、Plasma Mobile 与 GNOME 48.7 全部命中 Tier 1 HWC `DEVICE` 直扫，桌面拖拽达 106.2 FPS、静置 10 秒全进程 CPU 为 0 ms。** Firefox ESR / Chromium / VS Code / LibreOffice 单应用与 4 应用 240 s 并发长稳（峰值 26 应用进程）全程零崩溃、零 `am_kill`，退出后 `EGL mtrack` 与客体 FD 均净增 `+0`。

---

## 1. 三大原生 Linux 桌面实机验收（Release APK）

条件：Redmi 22101317C（Adreno 619，API 34，1080×2400 @ 120 Hz），`rosetta-release.apk`（ARM64 8 核，`top-app`），未修改 Debian Trixie ARM64 镜像，经 `/mnt/asl/opt/graphics/bin/asl-desktop-session` 启动。

| 桌面环境 | 显示与渲染栈 | 实机验收结论 |
|---|---|---|
| **Phosh**（`phoc` 0.46 / `wlroots` 0.18.2 / `Xwayland`，[`phosh/Dockerfile`](../../tests/desktop/phosh/Dockerfile)） | Atomic KMS（`/dev/dri/card0`）+ 硬件 GLES2 + Tier 1 HWC `DEVICE` 直扫（`AslLayer-0` + `AslLayer-3`，零 `AslFallback`） | **PASS**：120 Hz 首帧直出，桌面拖拽 **106.2 FPS**，横竖屏热插拔 ~220 ms，5× 转场零闪烁，全面屏安全区、触控/中文输入法、双向剪贴板与 `asl-guest-agent` 0.00% 空闲 CPU 全通 |
| **Plasma Mobile / KWin 6**（`kwin_wayland` 6.3.6 / `Xwayland`，[`plasma-mobile/Dockerfile`](../../tests/desktop/plasma-mobile/Dockerfile)） | Atomic KMS + `KWIN_COMPOSE=O2ES` + 宿主 EGL 共享组隔离 + Tier 1 HWC `DEVICE` 直扫（零 `AslFallback`） | **PASS**：UID 1000 免密 `sudo`，`plasmashell`/`dolphin`/`kalk`/`qmlkonsole`/`kwrite` 并发硬件渲染（QtQuick 走 MobileGlues GL 4.0），`--kwin-im` 中文输入、剪贴板与热插拔全通 |
| **GNOME Shell 48.7 / Mutter 16**（`gnome-shell --wayland` / `Xwayland` / `ibus`） | Atomic KMS + 硬件 GBM / `COGL_DRIVER=gles2` + HWC `DEVICE` 直扫 | **PASS**：概览、触控网格、GTK4 `kgx` 与 IBus `asl-ime` 自动装载通过，`login1.User` 零告警 |

---

## 2. 实屏 2D `wl_shm`、桌面交互、应用启动与常驻资源（当前绝对成本）

条件：同第 1 节（交互与静置指标采自提交 `d0afcace`；同机无原生 Linux 桌面对照）。

| 类别 / 场景 | 现行实测（绝对成本） | 关键明细 |
|---|---|---|
| `wl_shm` 1080×2400 局部 `256×256` 脏区（每帧填充 / 预填） | **83.78 FPS**（p50 11.86 ms）/ **78.61 FPS**（p50 12.74 ms） | Tier 1 HWC `DEVICE`（`AslLayer-0` = 1，零 `AslFallback`） |
| `wl_shm` 1080×2400 全帧 10.4 MiB 脏区（预填 / 每帧填充） | **46.82 FPS**（p50 20.93 ms）/ **41.61 FPS**（p50 23.76 ms） | 经 2 MiB `virtio-gpu-asg` 环上传与合成器重绘 |
| Phosh 桌面 / Nautilus `/usr` 拖拽（SF latency） | 桌面 **106.2 FPS** · GLES **82.9 FPS** · Vulkan **97.3 FPS** | 桌面 p50 8.35 ms / p95 16.71 ms；全部命中 Tier 1 直扫 |
| Phosh Nautilus `/usr/bin` 热滚动 / Plasma 抽屉滑动 | **16.6 FPS**（p50 33.8 ms）/ **45.6 FPS**（p50 17.1 ms） | ASG 双端 `sched_yield` 0 /s；真内核 `sync_file` 1,000 次 0 FD 泄漏 |
| 桌面应用稳态首帧启动（热 `SHC3` 中位数） | `kgx` **3.21 s** · `gnome-calculator` **3.70 s** · `gnome-text-editor` **4.49 s** · `nautilus /usr` **4.68 s** · `kwrite` **3.28 s** · `dolphin /usr` **5.14 s** | 完整 GTK4 / Qt6 应用冷起至首次呈现 |
| 原生输入与触控（`GameActivity` 4.4.2 + `libasl.graphics.client.so`） | **300/300 连续输入 · 6/6 触控点击** | 中文、退格、回车、Emoji 与双向剪贴板零丢字/零重复 |
| 桌面内 3D / Vulkan（全屏 `glmark2` / `vkcube`） | GLES2 **102 分** · MobileGlues GL 4.0 **102 分** · `vkcube` **50.6 FPS** | `texture` 110 FPS；`vkcube` 200 帧零 `EGL mtrack` 增量 |
| 8× 连续 GLES 泄漏压测与静置开销 | **+0 KiB**（`40,856 → 40,856 KiB`）· 静置 10 s 全进程 CPU **0 ms** | 静置 PSS：Phosh 冷 **81.5 MiB** / 热 **128.1 MiB**；Plasma Mobile **218.0 MiB**；后台隐藏 Dashboard `MainShellActivity` CPU **0.0%** |

---

## 3. 独占 KMS 桌面模式对照与全屏 3D 应用（当前绝对成本）

条件：Redmi 22101317C（Adreno 619，API 34，8 GiB RAM），`rosetta-release.apk`（基于提交 `734d47f9`），Phosh KMS 桌面（`1080×2306 @ 120 Hz`）；PSS 与 `EGL mtrack` 均按二进制 `MiB` 折算。

| 指标 | Mode 1：全桌面 Zink（`builtin:turnip` + 全局 Zink） | Mode 2：混合模式（`builtin:turnip`，原生 `phoc` + 按需 Zink，推荐） | Mode 3：`system`（高通原生 `phoc` + MobileGlues） |
|---|---|---|---|
| HWC 呈现层 | `AslFallback`（`CLIENT`，`wlroots` `XRGB8888` 格式 `5` 边界） | **`AslLayer-0`（`DEVICE`），`AslFallback=0`** | **`AslLayer-0`（`DEVICE`），`AslFallback=0`** |
| 静置客体 CPU（`phoc`/`Xwayland`/`phosh`/`agent`） | 0.0%（宿主 `top`） | **0.00% / 0.00% / 0.00% / 0.00%** | **0.00% / 0.00% / 0.20% / 0.00%** |
| 静置整套 / `GraphicsService` PSS（`EGL mtrack`） | 1,851.1 / 406.2 MiB（211.2 MiB） | **1,553.2 / 278.6 MiB（10.1 MiB）** | **1,522.7 / 129.9 MiB（9.6 MiB）** |
| 静置客体进程 PSS（`phoc` / `Xwayland` / `phosh`） | 142.2 / 104.0 / 253.5 MiB | 103.4 / 87.4 / 240.6 MiB | 91.9 / 82.7 / 223.8 MiB |
| Phosh 快捷栏滑动实屏 SF FPS（p50 / p95） | — | **49.19 FPS**（16.75 / 33.46 ms） | **47.87 FPS**（17.11 / 33.76 ms） |

- **全屏 3D 应用（`/usr/games/neverball`，Mode 2 混合模式 + Mesa 27.0 Zink GL 4.6 Compat over X11 GLX DRI3）**：
  - **实屏 FPS**：SurfaceFlinger `AslLayer-0`（`DEVICE`，`AslFallback=0`，5 组采样）中位数 **59.00 FPS**（55.31–61.11 FPS，p50 16.71 ms，p95 25.07 ms，max 25.13–33.41 ms，4/5 段 0% jank），实屏截帧动态变化且零画面撕裂或色偏。
  - **CPU 占用**：宿主 `top` 采样 `runsc-sandbox` ~120%、`neverball` ~108%、`GraphicsService` ~56%、`phoc` ~35%、`Xwayland` ~18%；客体 `/proc/stat` 采样 `neverball` 175.8%、`phoc` 66.8%、`Xwayland` 39.7%、`phosh` 0.0%。
  - **PSS 与显存泄漏审计**：整套 Rosetta PSS `1,844.9` → 峰值 **2,008.9 MiB**（`GraphicsService` 355.9 MiB、`neverball` 151.8 MiB、`runsc-sandbox` 138.2 MiB、`phoc` 103.8 MiB、`Xwayland` 81.7 MiB、`phosh` 237.1 MiB）→ 退出后 `1,698.5 MiB`；总 `EGL mtrack` `51,452 → 134,152 → 51,452 KiB`（**`+0 KiB`**，零泄漏）。`system` 下默认 MobileGlues 不实现 X11 GLX，无法直跑 GLX 桌面 3D 游戏，印证混合模式按需启用 Zink 的实用边界。

---

## 4. 重负载真实桌面应用长稳实测（Release APK）

条件：Redmi 22101317C（Adreno 619，API 34，8 GiB RAM，1080×2400 @ 120 Hz），Phosh KMS 桌面（Debian Trixie ARM64，`/dev/shm` 512 MiB），`rosetta-release.apk`（基于提交 `734d47f9` 并合入 `-Wl,-Bsymbolic-functions` 去 `RTLD_DEEPBIND` 与 gVisor `sendmsg` 过滤 `MSG_CMSG_CLOEXEC` 修复；同机无原生 Linux 对照，标为当前绝对成本）。

| 应用与驱动配置 | 时长 | 渲染路径与进程稳态 | 实屏 SF FPS（p50） | Host+Guest 峰值 PSS | 峰值 `EGL mtrack`（运行期增量 / 退出净增） | 客体 FD（前→峰→后） | 崩溃 / `am_kill` |
|---|---:|---|---|---:|---:|---|---|
| **Firefox ESR `153.9.0esr`**（`system`，原生 Wayland） | 180 s | 原生 `wayland-proxy` 零报错；MobileGlues `eglCreateContext` `0x300d`/`0x3000` 退回 SW-WR | 峰值 **47.88**（16.67 ms），活跃中位数 7.17 | **3,065.9 MiB**（`3,139,437 KiB`） | 49.9 MiB（**`+0 KiB`**） | `160 → 650 → 181` | `0 / 0` |
| **Firefox ESR `153.9.0esr`**（`builtin:turnip` 混合模式 + Zink） | 实时复验 | **硬件 WebRender**（`libEGL_zink` / `libGL_zink` / `libgallium_zink`，零 `EGLContext` 报错） | **43.25–59.47**（16.70 ms，jank 1.3%） | **2,965.0 MiB**（`3,036,151 KiB`） | **284.2 MiB**（运行期 `+234.4 MiB`，**`+0 KiB`**） | — | `0 / 0` |
| **Chromium `156.0.8078.159`**（`system`，Wayland + ANGLE GLES） | 180 s | **硬件 ANGLE GLES**（GPU `PID 563 → 563` 零重启，绑定 `libEGL_emulation`/`libGLESv2_emulation`，零 SwiftShader） | 峰值 **30.57**（16.71 ms），活跃中位数 **19.62** | **3,018.8 MiB**（`3,091,245 KiB`） | **165.7 MiB**（运行期 `+116.0 MiB`，**`+0 KiB`**） | `181 → 647 → 192` | `0 / 0` |
| **VS Code `1.151.1`**（`system`，50 文件 / 18.5k LOC 工作区） | 180 s | **硬件 Electron ANGLE GLES**（GPU `PID 778 → 778` 零重启，零 SwiftShader） | 编辑脉冲 1.88–8.55（峰值 8.55，116.96 ms） | **3,218.8 MiB**（`3,296,090 KiB`） | **125.6 MiB**（运行期 `+75.9 MiB`，**`+0 KiB`**） | `192 → 775 → 192`（**`+0`**） | `0 / 0`* |
| **LibreOffice Writer `26.8.3.1`**（`system`，50 页 `.docx`） | 90 s | GTK3 原生 Wayland（视觉滚屏变动 2/3，`non_black=93.4%`） | 中位数 **7.04** / 峰值 10.11（129.49 ms） | **2,243.2 MiB**（`2,297,083 KiB`） | 50.2 MiB（**`+0 KiB`**） | `229 → 266 → 229`（**`+0`**） | `0 / 0` |
| **LibreOffice Calc `26.8.3.1`**（`system`，5,000 行 `=SUM` `.xlsx`） | 90 s | GTK3 原生 Wayland（视觉滚屏变动 3/3，`non_black=92.3%`） | 中位数 **8.63** / 峰值 9.21（131.53 ms） | **2,247.4 MiB**（`2,301,388 KiB`） | 50.2 MiB（**`+0 KiB`**） | `229 → 264 → 229`（**`+0`**） | `0 / 0` |
| **4 应用并发长稳**（Firefox + LibreOffice + VS Code + Chromium，`system`） | 240 s + 30 s 冷却 | 峰值 **26 应用进程**（客体总计 47 进程），GPU `PID 1238 → 1238` 零重启，视觉滚屏变动 2/3 | 峰值 **26.82**（25.12 ms），活跃中位数 **12.32** | **4,148.0 MiB**（`4,247,502 KiB`）→ 冷却 **1,420.9 MiB** | **163.4 MiB**（运行期 `+113.7 MiB`，冷却后 **`+0 KiB`**） | `192 → 1,250 → 192`（**`+0`**） | **`0 / 0`** |

*注：全部 7 项长稳全程命中 Tier 1 `AslLayer-0`（`DEVICE`，`AslFallback=0`）；\*VS Code 期间系统仅回收无关后台 `com.miui.weather2`，Rosetta/ASL 全程零 `am_kill`/零 `lmkd`/零崩溃。同版本 Release APK 上 `gfxbench desktop_gl_mobileglues` 同步复验通过（`2,514.64 FPS`，p50 `0.241 ms`，`gl_errors=0`，校验和 `3163364679332930341`）。*

---

## 成本归因与覆盖缺口

- **浏览器与 Electron 稳态**：宿主模拟库以 `-Wl,-Bsymbolic-functions` 替代 `RTLD_DEEPBIND` 后，`libEGL_emulation`/`libGLESv2_emulation` 堆分配回归进程全局分配器（`mozjemalloc`/`PartitionAlloc`），Chromium 与 VS Code GPU 进程连续运行 180–240 s 零重启，全部 7 项长稳退出后 `EGL mtrack` 与客体 FD 均归基线；Firefox ESR 经 gVisor `sendmsg` 兼容过滤 `MSG_CMSG_CLOEXEC` 后默认原生 Wayland 直接可用，`system` 默认 MobileGlues 下因 `eglCreateContext` 返回 `0x300d` 退回 SW-WR，切至 `builtin:turnip` 混合模式 + `ASL_GL_BACKEND=zink` 即可激活完整硬件 WebRender（59.47 FPS，p50 16.70 ms，jank 1.3%）。
- **全帧 2D `wl_shm` 受限于 CPU 上传带宽**：1080×2400 全帧 10.4 MiB 经 CPU 分块上传至 ASG 环（41.6–46.8 FPS），局部 `256×256` 更新达 83.8 FPS；3D 与视频经 `zwp_linux_dmabuf_v1` 零拷贝直扫绕开该路径。

| 未覆盖项 | 当前边界 |
|---|---|
| 多硬件 Overlay 平面视频叠加 | 已验证主平面 `AslLayer-0` 直扫；多平面硬件视频叠加（`plane[1..2]`）在独占 KMS 下的帧率与功耗矩阵尚待补齐 |
| GNOME Shell 48 横屏热插拔与 IBus 汉字 | 竖屏主路径、触控网格与 GTK4 应用已实测；横屏热插拔与 IBus `asl-ime` 汉字提交尚待收口 |
