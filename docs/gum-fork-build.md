# Gum fork 与构建

- 上游固定节点：`frida/frida-gum` 的 `17.17.0`，提交 `ddc10c5559cbb41a3dd72866bfba6ff3945ffa5c`。
- 本项目 fork：[`LukeXeon/frida-gum` 的 `rosetta` 分支](https://github.com/LukeXeon/frida-gum/tree/rosetta)。已发布的 `cce0cf883bfaa68a4134380d882f64723485091a` 修复 ARM64 Stalker 的 32 个 Q 寄存器保存；本地提交另含 `af3bb81`（可选代码地址映射）、`bdf527b`（代码页边界续行）及代码块冷路径校验器，**尚未推送**。
- `third_party/frida-gum` 是源码子模块；原预编译静态库不再保存在主仓库。构建产物在子模块忽略目录 `build/rosetta-android-arm64/`，Frida 的版本锁定依赖在 `deps/`。

从干净检出构建时，先初始化递归子模块并安装 Android NDK r29。应用构建仍使用项目指定的 NDK r30。`a64shim/CMakeLists.txt` 调用 Frida 官方 `configure` 与 Ninja，生成单文件头和静态库；Corrosion 随后将同一 devkit 交给 Rust，Go 绑定脚本也使用该静态库并把内容哈希纳入缓存键。`a64shim/tools/headergen` 是独立宿主工具，只生成 C ABI 头，不链接宿主版 Gum。

本次在 4 KiB、API 36 Android ARM64 模拟器完成了以下检查：

| 检查 | 结果 |
| --- | --- |
| 最小向量探针 | 原版 Gum 的宿主回调改写 q16–q18 后，guest 检查失败；补丁库下 `gum_mask=0x0`、`callout_bad=0x0`。 |
| 双 FGS 目标回归 | 不同基址、含 ART＋Go 的两个 worker 均通过完整入口、栈保护页、缺页续跑、JIT 改写与地址偏移；JIT 现场的全 Q 检查 `bad_mask=0x0`。见[设备日志](../tests/gum_fgs_probe/results/2026-09-27-fork-logcat.txt)中 14:08–14:09 的结果。先前失败的普通中断路径也在两个 worker 中输出 `SAFE_POINT_PASS bad_mask=0x0`。 |
| 公开调用入口与队列 | 两个 FGS worker 的普通调用入口和偏移入口均通过；Rust 正式执行端的共享队列探针通过同上下文续跑、跨 task 与再次进入已缓存目标块，含 FD 传递模式。 |
| worker 独立预留 | 产品 Rust 预留逻辑在两个 ART＋Go FGS 进程均取得 256 GiB 并完成低页映射及底板恢复；原生进程重复运行显示宿主基址可以不同。 |
| 构建目标 | `frida_gum_devkit`、`a64shim_archive`、`a64shim_headers` 均通过；重新构建的 devkit 头与原版头字节一致。 |
| 完整 AAR | 本可行性分支尚无 `core/bind` 的 Go 导出入口；`rosetta_aar` 在 `gobind` 阶段报告 `no exported names`。该接线仍需在正式迁移时完成。 |

syscall 继续由 Gum callout 交接；本次没有引入 seccomp。修复范围与仍需检查的 CPU 状态见[向量现场修复](gum-fpsimd-review.md)。
