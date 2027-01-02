# 原生 ARM64 Wine 商业游戏真机实测（魔兽争霸 III）

[文档目录](../README.md) · [原生 ARM64 Wine 仿真器](../subsystems/execution/wine-compat.md) · [客体渲染栈](../subsystems/graphics/rendering.md) · [音频子系统](../subsystems/media/audio.md) · [验收结果](acceptance.md) · [术语表](../guide/glossary.md)

**在 Redmi 22101317C（Snapdragon 4 Gen 1 / SM4375，2×Cortex-A78 @ 2.02 GHz + 6×A55 @ 1.80 GHz，Adreno 619，Android 14 / API 34，`rosetta-release` 分包 APK）上，未修改的 32 位 Windows 商业游戏《魔兽争霸 III：冰封王座》（1.24e / `1.24.4.6387`）通过原生 ARM64 Wine 11.16 + `asl.xtajit.dll`（WoW64）+ `/dev/ntsync` + `builtin:turnip`（Vulkan `1.3.359`）跑通全屏 `2306×1080` D3D8 与 OpenGL 双图形路径。** 推荐的 **D3D8（D8VK `2.7.1`）** 路径在带完整音乐与音效下主菜单 **21.0–23.1 FPS**、实时遭遇战 **18.5–19.8 FPS**；**OpenGL（`-opengl`，X11 + Mesa Zink GL 4.6）** 路径主菜单 **17.2–17.6 FPS**、实时遭遇战 **14.1–14.5 FPS**；两路均在默认 `ASL_XTA64_TSO=2`、不设 `PULSE_LATENCY_MSEC` 下实现音频 **0 零值段、0 毛刺、AudioFlinger 0 欠载**，触控与键盘对战全程零崩溃、零 OOM。

---

## 1. 实机条件与 D3D8 / OpenGL 图形路径对照（Release 分包 APK）

条件：Redmi 22101317C（SM4375，Adreno 619，8 GiB RAM，Android 14 / API 34，4 KiB 页，`2400×1080` 屏 / `2306×1080` 全屏 `scale 1`）；`//app:rosetta_release_splits`（`versionName=2027.01.02-alpha.1`，`DEBUGGABLE=false`，`dexopt -m speed`，5 分包 `[base, audio, devtools, graphics, graphics_turnip]`，`base.apk` SHA-256 `132666f9…8ff0`）；Hangover ARM64 Wine `11.16` + `asl.xtajit.dll`（`ASL_XTA64_TSO=2`）+ `labwc`/`Xwayland` + `AudioService`（Oboe Shared `32 ms` 下限，不设 `PULSE_LATENCY_MSEC`）；用户自备《魔兽争霸 III：冰封王座》1.24e（`seenintromovie=1`），开启完整音乐与音效。同机无原生 Windows x86 对照，标为当前绝对成本。

| 渲染路径与启动方式 | 状态 | 全屏 `2306×1080` 实测帧率 | 关键 CPU 与音频实测（对战稳态，`100% = 1 核`） |
|---|---|---|---|
| **D3D8（推荐）**：`DXVK 2.7.1`（D8VK `d3d8.dll`）+ `winex11.drv` | **PASS（完整可玩）** | 主菜单 **21.0–23.1 FPS** · 对战 **18.5–19.8 FPS** | 宿主 `War3` `201%`（`154%u/47%s`）、`Sentry` `133.7%`（`52.3%u/81.3%s`）；`War3` 主线程 `94%`、`MSS_Timer` `18.2–24.4%`、`dxvk-submit/cs/queue` `25.6% / 20.6% / 10.2%`；PCM 0 零值段 / 0 阶跃毛刺、`AudioFlinger Underruns = 0` |
| **OpenGL（X11 + Zink）**：`-opengl` + `docker exec -e ASL_GL_BACKEND=zink`（Mesa `27.0.0-devel` Zink GL 4.6 Compat）+ `winex11.drv` | **PASS（完整可玩）** | 主菜单 **17.2–17.6 FPS** · 对战 **14.1–14.5 FPS** | 宿主 `War3` `120–122%`、`Sentry` `66–68%`；`War3` 主线程 `89.6%`、`MSS_Timer` `17.6%`、`gl0/gdrv0/zfq0` `10.4–12.2% / 5.8–6.6% / 6.4–9.8%`；`AudioFlinger Underruns = 0` |
| **OpenGL（Wayland + Zink）**：`-opengl` + `-e ASL_GL_BACKEND=zink` + `winewayland.drv` | 黑屏（`0 FPS`） | — | Zink 与音频线程正常初始化运行（`MSS_Timer 18.2%`），但 `winewayland.drv` 全屏 OpenGL 表面呈现黑屏 |
| **OpenGL（Wayland + MobileGlues）**：`-opengl` + 默认 `libasl.graphics.egl.so` / MobileGlues GL 4.0 + `winewayland.drv` | WGL 初始化失败 | — | MobileGlues 不提供旧版 OpenGL 1.x 固定管线兼容配置，`wgl:internal_context_create` 失败 |

- **交互与内存稳态**：D3D8 与 OpenGL（X11 + Zink）均通过触控与键盘完成菜单导航、Booty Bay 实时遭遇战、造兵（`5/10 → 6/10`）与小精灵采金（`500 → 740`，金矿 `12500 → 12200`），中文界面与音效稳定，零崩溃、零 `am_kill`。D3D8 对战稳态 PSS：`employee1`（Sentry）`700 MiB`、`employee15`（`War3.exe`）`685 MiB`、`employee3`（`GraphicsService`）`604 MiB`、主进程 `346 MiB`。同机运行 `//runtime/sentry/go/pkg/sentry/platform/asl:asl_test` 实测 **19/19 PASS（0.20 s）**。
- **D3D8 领先 OpenGL 25–35% 的原因**：D8VK 通过独立 `dxvk-cs`/`dxvk-submit` 线程异步提交 Vulkan 命令，把命令翻译从 `War3.exe` 主线程剥离；`-opengl` 下同步 `opengl32` / Mesa 调用链仍占用主线程所在单颗 A78 大核（但进程总线程更少，宿主 `Sentry` 占用更低）。

---

## 2. 真机全屏实拍（`2400×1080` 显示 / `2306×1080` 安全区）

![全屏 2306×1080 魔兽争霸 III D3D8 主菜单实拍（21.8 FPS，Turnip Adreno 619）](../assets/wine/war3-menu-fullscreen.webp)

*图 1：D3D8（D8VK `2.7.1`）主菜单（`21.8 FPS`，`Virtio-GPU GFXStream (Turnip Adreno (TM) 619)` / `Mesa 27.0.0-devel` / `D3D8`）。*

![全屏 2306×1080 魔兽争霸 III D3D8 暗夜精灵采金与造兵实拍（18.5 FPS）](../assets/wine/war3-skirmish-mining.webp)

*图 2：D3D8 实时对战交互（`18.5 FPS`，训练第 6 只小精灵并指派 3 只采金，可见 `+10` 浮字、`740` 黄金与 `被缠绕的金矿` 中文面板）。*

![全屏 2306×1080 魔兽争霸 III OpenGL Mesa Zink 人族对战实拍（14.5 FPS）](../assets/wine/war3-opengl-zink-skirmish.webp)

*图 3：OpenGL（`-opengl` + `ASL_GL_BACKEND=zink` + X11）人族开局实拍（`14.47 FPS`，渲染清晰无花屏）。*

---

## 3. 已知边界与当前瓶颈

| 维度 | 现行边界 |
|---|---|
| **单核大核上限** | SM4375 仅含 2 颗 A78 @ 2.02 GHz，对战时 `War3.exe` 主线程占用单颗大核 `90–94%`（`88.6%u`），构成当前首要帧率瓶颈（后续 `shim` 侧主要余量为 32 位 `CALL`/`RET` 返回预测） |
| **`winepulse` 125 Hz 系统态开销** | `audio_client_main`（`42.8%`）与 `audio_client_timer`（`21.4%`）按 `100–125 Hz` 节拍经 `ppoll`/`futex` 与 `AudioService` 同步，在双大核设备上使 `runsc-sandbox` 内核态占 `58–81%`（`14.7k–24.8k vcsw/s`） |
| **片头过场视频（`blizzard.ax`）** | 启动动画依赖 DirectShow 滤镜 `blizzard.ax` 及未实现的 MMX 非临时访存指令（`MOVNTQ`/`MASKMOVQ`），需设注册表 `seenintromovie = 1` 跳过片头 |
| **OpenGL 路径选择边界** | `ASL_GL_BACKEND=zink` 需在 `docker run`/`docker exec` 入口传入（不能仅在容器内子 shell `export`），且当前仅 **X11 + Zink** 正常出图；`winewayland.drv` 下 Zink 黑屏，MobileGlues 不支持 GL 1.x 固定管线兼容上下文 |
