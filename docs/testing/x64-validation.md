# Box64 与 Wine 兼容层验证

[文档目录](../README.md) · [验收契约](validation.md) · [x86_64 兼容层](../subsystems/execution/x64-compat.md) · [Wine 兼容层](../subsystems/execution/wine-compat.md) · [验收结果](../results/acceptance.md#box64-官方测试) · [术语表](../guide/glossary.md)

**Linux x86/x64 统一用 Box64 / Box32 官方测试集验收，Windows ARM64EC / WoW64 仿真 DLL 用构建期 `pe_audit`、设备端 `wine-probe` 与参考 Wine 11 容器自检（`tests/wine/`）验证；gVisor x64 仅保留主动诊断能力。**

```mermaid
flowchart TB
    A["ARM64 验收"] --> G["gVisor 原版全部目标<br/>同产物零回退"]
    X["Linux x86 / x64 验收"] --> T["对应成品版本的<br/>Box64（34 项）+ Box32（24 项）官方测试集"]
    T --> P["现有 binfmt / assets API / Sentry / 执行端"]
    P --> R["原退出码 + 逐字节参考输出匹配"]
    W["Wine PE 验证"] --> PE["pe_audit + wine-probe + Wine 11 容器 E2E（tests/wine）"]
    D["主动诊断"] -.-> V["gVisor x64 runner<br/>不纳入默认队列与验收门槛"]
```

## 跑什么、怎样算通过

采用与[当前 xta64 资源](../subsystems/execution/x64-compat.md#构建资源版本与装载适配)对应的上游清单，参数以 [tests/CMakeLists.txt](https://github.com/ptitSeb/box64/blob/2f130fab1d6e1a4ee8a71dc60cfdfcc839ad192a/tests/CMakeLists.txt) 为准，判定遵循 [runTest.cmake](https://github.com/ptitSeb/box64/blob/2f130fab1d6e1a4ee8a71dc60cfdfcc839ad192a/runTest.cmake)。

| 项目 | 契约 |
|---|---|
| 变体 | xta64 按 Linux ARM64/glibc 启用 `BOX32` 构建，选用上游非 Android 的 64 位与 32 位 Linux 分支，不换成 bionic 的 `_android` 测试件。 |
| 集合 | 64 位 34 项（`tests/test01`–`test35`，上游停用 `test14`）与 32 位 24 项（`tests32/test01`–`test28`，含 `arpl_32bits` 与 `conditionalThreads_32bits_nocosim`）。 |
| 覆盖 | 启动与 syscall、参数、整数/浮点/SIMD、32 位段/BCD/ARPL/x87、线程/TLS、fork、信号/longjmp、上下文、装载与多次 `dlopen`、锁与页边界。 |
| 输入与参数 | 保持原 ELF、测试库、参考文本及 `FASTROUND`/`FASTNAN`/`SYNC_ROUNDING`/`AVX`/`X87DOUBLE` 等设置，不改测试体或按失败删项。 |
| 判定 | `BOX64_LOG=0`、`BOX64_NOBANNER=1`、`BOX64_DYNACACHE=0`；退出码 0 且 stdout 按上游规则逐字节匹配参考输出，stderr 独立保存。 |
| 执行链 | 同一冻结 APK、CLI、xta64 与输入，经现有 binfmt 与执行端执行，运行资源只来自 APK assets API。 |

`@box64_src` 由 `bazel/overlays/remote_deps.MODULE.bazel` 固定拉取官方归档，xta64 兼容层与测试集来自同一提交。测试入口直接消费构建期解析只读 `tests/CMakeLists.txt` 产出的 `@box64_src//:official_tests{,32}_manifest` 与 `official_tests{,32}_data`（由宿主单测锁死），不依赖宿主 CMake/CTest，也不手工维护第二份清单。原生 DBT 探针、性能跑分与 ARM64 baseline 均不能折算为官方测试集通过。

## 运行 Box64 / Box32 官方测试

只需 `adb` 与已安装的产品 APK（宿主 CLI 与测试清单/数据均由 Bazel 自动提供）。原测试 ELF、`x64lib` 与 `x86lib` 作为普通 rootfs 输入，xta64 loader 与运行库来自已安装 APK。运行前入口会先打开已安装 App 的主界面并保持前台（原因见[设备规则](overview.md#设备规则)），不修改电源策略。

```sh
# 仅求值并查看完整上游清单，不连接设备（支持 --arch 64|32|all）
bazel run --config=local //tests/device -- box64 --arch all --list

# 每项独立容器顺序执行：64 位（默认 34 项）、32 位（--arch 32，24 项）或全部（--arch all，58 项）
bazel run --config=local //tests/device -- box64 --arch all --serial <设备序列号>
```

结果默认输出到 `tests/build/reports/box64-<时间>`（可用 `--report` 指定）：`manifest.json` 保存上游清单与环境，`logs/<测试名>/` 保存 OCI 配置与原始 `stdout`/`stderr`，`summary.json` 汇总结果。仅当退出码为 0、stdout 逐字节匹配参考输出且 `runsc list --quiet` 不再返回对应容器 ID 时才计为通过；单项目失败或超时不中止其余项。

入口为每项设置 600 秒防挂起上限（项目入口约定，非 Box64 上游正确性要求）：超时先中止 CLI，再经 kill/delete 回收容器并保留超时记录。测试环境只继承上游声明参数与 `runTest.cmake` 设置，不继承宿主机 `BOX64_*` 或 `INTERPRETER`；测试 rootfs 置于 App 私有目录且每轮新建。

## Wine ARM64EC / WoW64 仿真器验证

Wine 侧 PE 仿真 DLL 的设计与导出契约见 [Wine 兼容层](../subsystems/execution/wine-compat.md)，验证分为四层：

1. **构建期 `pe_audit` 门禁**：`bazel build //guest/xta64/wine:asl.xtajit64.dll //guest/xta64/wine:asl.xtajit.dll`（随 `//app:rosetta_*` 与质量门自动执行），经 NDK `llvm-readobj` 审计 `asl.xtajit64.dll`（ARM64EC、CHPE v2 `LoadConfig` 与 `RedirectionMetadata`、20 项 `.def` 导出、仅导入 `ntdll.dll`）与 `asl.xtajit.dll`（ARM64、22 项 `.def` 导出、仅导入 `ntdll.dll`/`wow64.dll`）。
2. **设备端 `/dev/xta64` 快速路径探针**：在真机运行 `//guest/xta64/wine:wine_probe`，经静态 A64 guest 直连 `xta64_wine` 与 `/dev/xta64` 验证 ARM64EC/WoW64 上下文转换与执行入口：
   ```sh
   bazel run --config=local //tests/device -- wine-probe --serial <设备序列号>
   ```
3. **容器端原生 Wine 冒烟 PE**：`bazel build //guest/xta64/wine:smoke_x64 //guest/xta64/wine:smoke_x86` 交叉编译最小 x64/x86 Windows PE（`smoke_x64.exe`、`smoke_x86.exe`），用于在搭载原生 ARM64 Wine 10/11 的容器内验证端到端加载与执行。
4. **参考 Wine 11 容器端到端自检（`tests/wine/`）**：先经 `devtools docker` 构建参考镜像 `rosetta-wine:latest`（Hangover 11.16 + Wine Mono 11.3.0 + Wine Gecko 2.47.4 + DXVK 3.2.1/2.7.1/1.10.3 + VKD3D-Proton 3.2，不含 FEX/Box64），再经 `//tests/device -- wine` 注入 `smoke_{x64,x86}.exe` 与 `wine_stack_probe_{x64,x86}.exe` 执行 `asl-wine-selftest`，逐项校验 `WINEDEBUG=+module` 确认加载 `asl.xtajit64.dll`/`asl.xtajit.dll`、`/dev/ntsync` 与 `wineserver` FD、`mono_smoke_{x64,x86}.exe`（JIT/SEH/GC/同步）、`gecko_mshtml`（`mshtml.dll`/`xul.dll`）、`winevulkan`、DXVK（`d3d9` 与 `d3d11` 离屏清屏读回）及 VKD3D-Proton（Vulkan ≥ 1.3 时测试 `d3d12`，否则自动跳过）：
   ```sh
   bazel run --config=rbe_run //devtools/python/cli:devtools -- --device <设备序列号> docker
   docker --context asl build -t rosetta-wine:latest tests/wine
   bazel run --config=local //tests/device -- wine --serial <设备序列号>
   ```
   结果写入 `tests/build/reports/wine-<时间>/{summary.json,stdout.log,stderr.log}`；详见 [tests/wine/README.md](../../tests/wine/README.md)。

底层 `/dev/xta64` 与 Hosted 隔离探针（不替代 APK 验收）可经 `//tests/device -- execution`、`floating` 与 `box64-suite` 运行，详见 [tests/hosted](../../tests/hosted/README.md)。

## 失败归属

Linux x86/x64 失败归属见 [x86_64 兼容层](../subsystems/execution/x64-compat.md#已知上游边界与失败归属)；gVisor x64 主动诊断入口见[上游测试](upstream-tests.md#x64-诊断)。
