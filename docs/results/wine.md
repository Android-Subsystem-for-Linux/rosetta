# 原生 ARM64 Wine 商业游戏真机实测（魔兽争霸 III）

[文档目录](../README.md) · [原生 ARM64 Wine 仿真器](../subsystems/execution/wine-compat.md) · [客体渲染栈](../subsystems/graphics/rendering.md) · [音频子系统](../subsystems/media/audio.md) · [验收结果](acceptance.md) · [术语表](../guide/glossary.md)

**在 Redmi 22101317C（Snapdragon 4 Gen 1 / SM4375，2×Cortex-A78 @ 2.02 GHz + 6×A55 @ 1.80 GHz，Adreno 619，Android 14 / API 34，`rosetta-release` 分包 APK）上，未修改的 32 位 Windows 商业游戏《魔兽争霸 III：冰封王座》（1.24e / `1.24.4.6387`）通过原生 ARM64 Wine 11.16 + `asl.xtajit.dll`（WoW64）+ `/dev/ntsync` + `builtin:turnip`（Vulkan `1.3.359`）跑通全屏 `2306×1080` D3D8 与 OpenGL 双图形路径。** 推荐的 **D3D8（D8VK `2.7.1`）** 路径在带完整音乐与音效下主菜单 **25.3–26.7 FPS**（`Scale: 2` 达 **29.3 FPS**）、实时遭遇战 **22.6–22.9 FPS**；**OpenGL（`-opengl`，X11 + Mesa Zink GL 4.6）** 路径主菜单 **17.9–18.5 FPS**、实时遭遇战 **16.4–16.7 FPS**；两路均在默认 `ASL_XTA64_TSO=2`、不设 `PULSE_LATENCY_MSEC` 下由 `AudioService` 自动协商 Shared `20 ms` `minreq`（`55 Hz` 节拍），实现音频 **0 零值段、0 毛刺、AudioFlinger 0 欠载**，触控与键盘对战全程零崩溃、零 OOM。

---

## 1. 实机条件与 D3D8 / OpenGL 图形路径对照（Release 分包 APK）

条件：Redmi 22101317C（SM4375，Adreno 619，8 GiB RAM，Android 14 / API 34，4 KiB 页，`2400×1080` 屏 / `2306×1080` 全屏 `scale 1`）；`//app:rosetta_release_splits`（`DEBUGGABLE=false`，`dexopt -m speed`，5 分包 `[base, audio, devtools, graphics, graphics_turnip]`，`base.apk` SHA-256 `c02e8f79`、`split-audio` `447ed05a`）；Hangover ARM64 Wine `11.16` + `asl.xtajit.dll`（`ASL_XTA64_TSO=2`）+ `labwc`/`Xwayland` + `AudioService`（Oboe Shared `32 ms` 下限 / PA `minreq = 7680 B` `20 ms`，不设 `PULSE_LATENCY_MSEC`）；用户自备《魔兽争霸 III：冰封王座》1.24e（`seenintromovie=1`），开启完整音乐与音效。同机无原生 Windows x86 对照，标为当前绝对成本。

| 渲染路径与启动方式 | 状态 | 全屏 `2306×1080` 实测帧率 | 关键 CPU 与音频实测（对战稳态，`100% = 1 核`） |
|---|---|---|---|
| **D3D8（推荐）**：`DXVK 2.7.1`（D8VK `d3d8.dll`）+ `winex11.drv` | **PASS（完整可玩）** | 主菜单 **25.3–26.7 FPS** · 对战 **22.6–22.9 FPS** | 宿主 `War3` `163.2%`、`Sentry` `94.2%`（`55.4%s`，`19.2k vcsw/s`）；`War3` 主线程 `92.0%`、`MSS_Timer` `21.6%`、客体音频三线程合计 `43.8%`（`audio_client_timer` `55.2 vcsw/s`）；PCM 0 零值段 / 0 阶跃毛刺、`AudioFlinger Underruns = 0` |
| **OpenGL（X11 + Zink）**：`-opengl` + `docker exec -e ASL_GL_BACKEND=zink`（Mesa `27.0.0-devel` Zink GL 4.6 Compat）+ `winex11.drv` | **PASS（完整可玩）** | 主菜单 **17.9–18.5 FPS** · 对战 **16.4–16.7 FPS** | 宿主 `Sentry` `74.8%`、`gl0` `14.4%`、`audio_client_timer` `53.6 vcsw/s`；`AudioFlinger Underruns = 0` |
| **OpenGL（Wayland + Zink）**：`-opengl` + `-e ASL_GL_BACKEND=zink` + `winewayland.drv` | 黑屏（`0 FPS`） | — | Zink 与音频线程正常初始化运行，但 `winewayland.drv` 全屏 OpenGL 表面呈现黑屏 |
| **OpenGL（Wayland + MobileGlues）**：`-opengl` + 默认 `libasl.graphics.egl.so` / MobileGlues GL 4.0 + `winewayland.drv` | WGL 初始化失败 | — | MobileGlues 不提供旧版 OpenGL 1.x 固定管线兼容配置，`wgl:internal_context_create` 失败 |

- **交互与基础验证**：D3D8 与 OpenGL（X11 + Zink）均通过触控与键盘完成菜单导航、Booty Bay 实时遭遇战、训练小精灵（`5/10 → 6/10`、`500 → 440` 黄金）与采金交互，中文界面与音效稳定，App PSS 稳态 `163.5 MiB`，零崩溃、零 `am_kill`。同机实测 `asl_test` **19/19 PASS（0.20 s）**、Box64 `tests/test32`（`x87pc` 24 位 `PC=0`）逐字节匹配 `ref32.txt`；`speedtest1` x64 `c0`（`TSO=2`）实测 `11.85 s`（`simpleperf` 间接分支较无 RAS 基线降 `48%`，硬件 RSB `RET` 命中生效）。
- **D3D8 领先 OpenGL 的原因**：D8VK 通过独立 `dxvk-cs`/`dxvk-submit` 线程异步提交 Vulkan 命令，把命令翻译从 `War3.exe` 主线程剥离；`-opengl` 下同步 `opengl32` / Mesa 调用链仍占用主线程所在单颗 A78 大核（但进程总线程更少，宿主 `Sentry` 占用更低）。

---

## 2. 真机全屏实拍（`2400×1080` 显示 / `2306×1080` 安全区）

![全屏 2306×1080 魔兽争霸 III D3D8 主菜单实拍（26.7 FPS，Turnip Adreno 619）](../assets/wine/war3-menu-fullscreen.webp)

*图 1：D3D8（D8VK `2.7.1`）主菜单（`26.7 FPS`，`Virtio-GPU GFXStream (Turnip Adreno (TM) 619)` / `Mesa 27.0.0-devel` / `D3D8`）。*

![全屏 2306×1080 魔兽争霸 III D3D8 暗夜精灵采金与造兵实拍（20.5 FPS）](../assets/wine/war3-skirmish-mining.webp)

*图 2：D3D8 实时对战交互（`20.5 FPS`，训练第 6 只小精灵并指派采金，可见 `440` 黄金、`6/10` 人口与 `被缠绕的金矿` 中文面板；稳态对战 `22.6–22.9 FPS`）。*

![全屏 2306×1080 魔兽争霸 III OpenGL Mesa Zink 兽族对战实拍（16.73 FPS）](../assets/wine/war3-opengl-zink-skirmish.webp)

*图 3：OpenGL（`-opengl` + `ASL_GL_BACKEND=zink` + X11）兽族开局实拍（`16.73 FPS`，渲染清晰无花屏）。*

---

## 3. 已知边界与当前瓶颈

| 维度 | 现行边界 |
|---|---|
| **单核大核上限** | SM4375 仅含 2 颗 A78 @ 2.02 GHz，对战时 `War3.exe` 主线程仍占用单颗大核 `92%`，构成当前首要帧率瓶颈 |
| **宿主 Sentry 核耗** | 音频协商至 `55 Hz` 与延迟 `HostFence` 挂接后，D3D8 对战期 `runsc-sandbox` 占用 `94.2%`（`55.4%s`，`19.2k vcsw/s`），主要来自 GPU `execbuf` / `ntsync` 同步与音频唤醒 |
| **片头过场视频（`blizzard.ax`）** | `blizzard.ax` 所需的 MMX `MOVNTQ`/`MASKMOVQ` 已完整实现，`seenintromovie = 0` 下零 `SIGILL`/`c000001d` 崩溃；但无 Zink 时 DirectShow 经 `wined3d` 软件 blit 输出黑帧，常规游玩建议设 `seenintromovie = 1` 跳过 |
| **OpenGL 路径选择边界** | `ASL_GL_BACKEND=zink` 需在 `docker run`/`docker exec` 入口传入（不能仅在容器内子 shell `export`），且当前仅 **X11 + Zink** 正常出图；`winewayland.drv` 下 Zink 黑屏，MobileGlues 不支持 GL 1.x 固定管线兼容上下文 |
