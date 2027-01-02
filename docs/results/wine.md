# 原生 ARM64 Wine 商业游戏真机实测（魔兽争霸 III）

[文档目录](../README.md) · [原生 ARM64 Wine 仿真器](../subsystems/execution/wine-compat.md) · [代码生成](../subsystems/execution/codegen.md) · [x86 / x64 前端](../subsystems/execution/x64-frontend.md) · [音频子系统](../subsystems/media/audio.md) · [asl 执行平台](../subsystems/kernel/asl-platform.md) · [验收结果](acceptance.md) · [术语表](../guide/glossary.md)

**在 Redmi 22101317C（Snapdragon 4 Gen 1 / SM4375，2×Cortex-A78 @ 2.02 GHz + 6×A55 @ 1.80 GHz，Adreno 619，Android 14 / API 34，`rosetta-release` 分包 APK）上，未修改的 32 位 Windows Direct3D 8.1 商业游戏《魔兽争霸 III：冰封王座》（1.24e / `1.24.4.6387`，重度 x87 浮点与 Miles Sound System 音频）通过原生 ARM64 Wine 11.16 + `asl.xtajit.dll`（WoW64）+ `DXVK 2.7.1`（D8VK `d3d8.dll`）+ `builtin:turnip`（Vulkan 1.3.359）+ `AudioService` 跑通全屏 `2306×1080` 完整交互对战。** 经两阶段内联/块内寄存器缓存 x87、32 位 `Isa::X86` 基址影子、`platform/asl` 自旋治理与 `AudioService` 32 ms Shared 延迟下限优化后，带完整音乐与音效的主菜单帧率从 **9.0 FPS 提升至 21.0–23.1 FPS（2.4–2.6×）**、实时对战从 **~7–8 FPS 提升至 18.5–19.8 FPS（~2.5×）**、`MSS_Timer`（`Mp3dec.asi`）CPU 占用下降 **3.5–4×（76–85% → 18.2–24.4%）**，且不设 `PULSE_LATENCY_MSEC` 即实现 **0 零值段、0 爆音毛刺、AudioFlinger 0 欠载**；同机 `platform/asl` 原生 Android 单测 **`19/19 PASS`**。

---

## 1. 实机环境、运行链路与真机实拍（Release 分包 APK）

**本节记录本轮验收的软硬件栈与真机全屏截图，验证 32 位 WoW64 指令翻译、D3D8 → Vulkan 硬件渲染、中文字体、音频输出与触控/键鼠交互的端到端可用性。**

| 维度 | 实测条件 |
|---|---|
| 设备与 SoC | Redmi 22101317C（SM4375：2×A78 @ 2.02 GHz + 6×A55 @ 1.80 GHz，Adreno 619，8 GiB RAM，Android 14 / API 34，4 KiB 页，`2400×1080` 屏幕 / `2306×1080` 全屏安全区） |
| Release 产物 | `//app:rosetta_release_splits`（`versionName=2027.01.02-alpha.1`，`DEBUGGABLE=false`，`dexopt -m speed`，5 分包 `[base, audio, devtools, graphics, graphics_turnip]`；`rosetta-release-base.apk` SHA-256 `132666f9…8ff0`） |
| Wine 与图形/音频栈 | Hangover 原生 ARM64 Wine `11.16` + `asl.xtajit.dll`（WoW64，默认 `ASL_XTA64_TSO=2` `ScalarTso`）+ `/dev/ntsync` + `DXVK 2.7.1`（含 D8VK `d3d8.dll`）+ `builtin:turnip`（Mesa `27.0.0-devel`，Vulkan `1.3.359`）+ `labwc` / `Xwayland`（`scale 1`）+ `AudioService`（PulseAudio `srbchannel` + Oboe Shared，**不设** `PULSE_LATENCY_MSEC`） |
| 测试软件 | 《魔兽争霸 III：冰封王座》1.24e（`1.24.4.6387`，32 位 x86 PE，用户自备测试载荷，不入仓），启动参数 `War3.exe`（全屏 D3D8，开启 `DXVK_HUD=fps,devinfo,api`） |

![全屏 2306×1080 魔兽争霸 III 主菜单实拍（21.8 FPS，Turnip Adreno 619 / D3D8）](../assets/wine/war3-menu-fullscreen.webp)

*图 1：Redmi 22101317C 全屏 `2306×1080` 主菜单（`21.8 FPS`，3D 冰封王座动态背景与中文界面完整呈现，左上角 HUD 显示 `Virtio-GPU GFXStream (Turnip Adreno (TM) 619)` / `Mesa 27.0.0-devel` / `D3D8`）。*

![全屏 2306×1080 暗夜精灵遭遇战实拍（19.0 FPS，Booty Bay）](../assets/wine/war3-skirmish-nightelf.webp)

*图 2：Booty Bay 自定义地图暗夜精灵开局（`19.0 FPS`，生命之树与缠绕金矿渲染完整，无花屏或偏色）。*

![全屏 2306×1080 暗夜精灵采金与造兵交互实拍（18.5 FPS，+10 采金与 6/10 人口）](../assets/wine/war3-skirmish-mining.webp)

*图 3：通过 Android 触控与键盘交互训练第 6 只小精灵（人口 `5/10 → 6/10`）、选中并指派 3 只小精灵进入`被缠绕的金矿`采金（黄金 `500 → 440 → 480 → 740`，金矿余量 `12500 → 12200`，图中可见 `+10` 采金浮字与完整中文面板，`18.5 FPS`）。*

---

## 2. 启动期兼容性根因修复

实机调通 32 位商业游戏前定位并修复了两处阻断性根因缺陷（均已在 RBE 与真机上回归闭合，实现细节以对应子系统文档为准）：

| 问题现象 | 根因与修复 | 权威文档 |
|---|---|---|
| Wine 11.16 加载 PE 镜像时 `VirtualProtect` 权限收缩触发异常 | `AddressSpace::ProtectIfMapped` 仅按全覆盖子区间收窄权限，未对部分重叠映射求交集裁剪；修复为按映射交集精确收窄并同步调和 | [双宿主页虚拟化](../subsystems/execution/subpage-virtualization.md) |
| `Game.dll` 初始化期间执行 `LDMXCSR` 触发非法 `#GP` | `FXSAVE`/`LDMXCSR` 的 `MXCSR_MASK` 缺少 DAZ（Denormals-Are-Zero，bit 6）位（`0xffbf` → `0xffff`）；修复掩码并收紧 `tests/fex_asm/baseline_xfail.json` 中 `vldmxcsr.asm` | [x86 / x64 前端](../subsystems/execution/x64-frontend.md) |

---

## 3. 性能与音频分阶段实测对照（Release APK，全屏 `2306×1080`）

**本节在同设备、同分辨率（`2306×1080` 全屏 `scale 1`）、同默认内存序（`ASL_XTA64_TSO=2`）和开启完整游戏音乐与音效的口径下，对比基线与两轮优化后的帧率、分线程 CPU 与音频波形指标。** 结论：帧率提升 **2.4–2.6×**，音频解码线程 CPU 下降 **3.5–4×**，且在不配置任何客户端延迟覆盖的情况下实现零爆音、零欠载。

优化组成：
1. **x87 两阶段优化（[x86 / x64 前端](../subsystems/execution/x64-frontend.md#系统与-x87fp-状态指令) · [精确恢复](../subsystems/execution/recovery.md)）**：Phase 1 为热路径 x87 访存/算术/栈/比较指令提供逐条内联 A64 快速路径；Phase 2 在块内以 `d20..d27` 建立 `f64` 寄存器缓存并配 `X87CacheState` 精确恢复，将连续 x87 蝶形热区压缩至约 4.1 条 A64/x87（对比 Phase 1 约 54 条与基线跳板路径）。
2. **32 位 `Isa::X86` 基址影子与直接寻址（[代码生成](../subsystems/execution/codegen.md#基址影子)）**：无段覆盖 32 位 `LEA` 直接发射 32 位 `ADD/SUB Wd` 消除尾部截断；对 32 位 `Isa::X86` 开放零位移无守卫 `UXTW` 影子与 `|disp| <= 4064` 3 指令零 NZCV 回绕守卫影子（配产物尾部无影子冷慢路径体），将 `LRCPC2` 下热 `[reg + simm9]`（含 x87 缓存段 `FLD`/`FMUL`/`FSTP`）从 3 条串行指令折叠为单条 `LDAPUR`/`STLUR [Xshadow, #simm9]`。
3. **Sentry `platform/asl` 自旋与等待者治理（[asl 执行平台](../subsystems/kernel/asl-platform.md)）**：并发自旋上限收敛至 `spinBudget = 1`、移除隐藏 `2×` 乘数并改为 `[5, 40] µs` 2-competitive 自适应上限、引入单等待者不可变截止时间与每 `Context` 直睡退避；同机 Android ARM64 `asl_test` **19/19 PASS（0.20 s）**。
4. **`AudioService` Shared 模式 32 ms 动态延迟下限（[音频子系统](../subsystems/media/audio.md)）**：非 Exclusive 的 Oboe Shared 输出通路将动态配置延迟下限设为 `32 ms`（此前为 `8 ms`），吸收高负载下的 Wine `winepulse` 定时抖动并彻底消除爆音与零值欠载。

| 实测指标（`2306×1080` 全屏，音乐与音效开启） | 调通基线（仅兼容性修复） | 阶段 1（内联 x87 + 32 ms 音频下限） | **当前合入（块内 x87 缓存 + `Isa::X86` 影子 + `platform/asl` 治理）** |
|---|---:|---:|---:|
| **主菜单帧率（带音乐）** | `9.0 FPS`（窗口 `11.6`） | `16.6–17.1 FPS`（静音 `24.1`） | **`21.0–23.1 FPS`**（较阶段 1 **+27–35%**；较基线 **2.4–2.6×**） |
| **实时遭遇战帧率（Booty Bay）** | `~7–8 FPS` | `14.6 FPS` | **`18.5–19.8 FPS`**（较阶段 1 **+30–36%**；较基线 **~2.5×**） |
| **`MSS_Timer`（`Mp3dec.asi`）CPU%** | `76–85%` | `60–74%` | **`18.2–24.4%`**（较基线 **下降 3.5–4×**，MP3 解码净开销仅 ~5–6%） |
| **对战宿主 `War3` / `Sentry` CPU%** | — | `230–286%`（`194–247%u`）/ `114–207%`（`62–112%u`, `52–95%s`） | **`201%`（`154%u / 47%s`）/ `133.7%`（`52.3%u / 81.3%s`）**（高 +36% 帧率下宿主 `War3` 降 ~30%、Sentry 用户态降 ~40%） |
| **对战 `dxvk-submit` / `cs` / `queue` CPU%** | — | `12.4% / 7.6% / 4.0%` | **`25.6% / 20.6% / 10.2%`**（图形帧吞吐同步放大 2.1–2.7×） |
| **音频波形（不设 `PULSE_LATENCY_MSEC`）** | `8 ms` 下限，24 段零值爆音 | `32 ms`，0 段零值，4 处毛刺 | **`configured 32000 µs`，0 段零值，0 处阶跃毛刺（`d1 > 0.08`）**（7.7 s 菜单 + 7.6 s 对战采样），`AudioFlinger Underruns = 0`（`29.0 ms`） |

*注：CPU% 按 Android `top`/进程采样口径 `100% = 1 核` 计；SM4375 仅含 2 颗 Cortex-A78 大核与 6 颗 A55 小核。同机无原生 Windows x86 对照，标为当前绝对实测与优化前后同机对照。*

---

## 4. 交互、内存稳态与当前性能/兼容边界

- **完整交互与长稳**：全屏模式下通过 Android 触控与键盘完成 主菜单 → 单人模式 → 自定义游戏（`Booty Bay`）→ 暗夜精灵开局、造兵（`5/10 → 6/10`）与指派小精灵采金（`500 → 740` 黄金、金矿 `12500 → 12200`），画面、中文文本与音乐音效持续稳定，全程零崩溃、零 OOM / `am_kill`。
- **内存占用（对战稳态 PSS）**：`employee1`（Sentry）`700 MiB`、`employee15`（`War3.exe`）`685 MiB`、`employee3`（`GraphicsService`）`604 MiB`、主进程 `app` `346 MiB`。

| 当前边界 / 剩余瓶颈 | 现象与归因 |
|---|---|
| **单核大核上限（SM4375 A78 @ 2.02 GHz）** | 对战时 `War3.exe` 主线程已跑满单颗 A78 大核（`94%`，其中 `88.6%` 用户态），呈现显著单线程 CPU 瓶颈。后续在 `shim` 侧若需继续推高 32 位 x86 帧率，首要剩余杠杆是 `CALL`/`RET` 返回地址栈（消除 `LookupCache` L2 缺失与间接 `BR` 分支预测惩罚） |
| **`winepulse` 125 Hz 轮询系统态开销** | `audio_client_main`（`42.8%`）与 `audio_client_timer`（`21.4%`）按 `100–125 Hz` 节拍通过 `ppoll`/`futex` 与 `AudioService` 交互（经 `strace` 确认为正常节拍而非忙等），在双核大核受限设备上带动 `runsc-sandbox` 内核态维持 `58–81%`（`14.7k–24.8k vcsw/s`） |
| **片头过场视频（`blizzard.ax`）** | 1.24e 启动片头播放依赖 DirectShow 滤镜 `blizzard.ax` 及未实现的 MMX 非临时访存指令（`MOVNTQ`/`MASKMOVQ`）；当前需在游戏注册表设置 `seenintromovie = 1` 跳过片头直入主菜单 |
| **OpenGL 后端（`-opengl`）** | 默认 Direct3D 8.1 走 DXVK/D8VK + `builtin:turnip` 完整可用；显式传 `-opengl` 时在当前 Wine + Xwayland 组合下会遇 `EGL_BAD_DISPLAY`，建议使用默认 D3D8 路径 |
