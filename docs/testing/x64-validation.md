# Box64 官方测试

[文档目录](../README.md) · [验收契约](validation.md) · [x86_64 兼容层](../subsystems/execution/x64-compat.md) · [验收结果](../results/acceptance.md#box64-官方测试) · [术语表](../guide/glossary.md)

**x86 与 x64 统一用 Box64 / Box32 官方测试集验收；gVisor x64 只保留主动诊断能力。**

```mermaid
flowchart TB
    A["ARM64 验收"] --> G["gVisor 原版全部目标<br/>同产物零回退"]
    X["x64 验收"] --> T["对应成品版本的<br/>Box64 官方测试集"]
    T --> P["现有 binfmt / assets API<br/>Sentry / 执行端"]
    P --> R["原退出码 + 原参考输出<br/>完整测试清单"]
    D["主动诊断"] -.-> V["gVisor x64 runner<br/>不纳入默认队列和验收门槛"]
```

## 跑什么、怎样算通过

采用与[当前 xta64 资源](../subsystems/execution/x64-compat.md#构建资源版本与装载适配)对应的上游清单，参数以 [tests/CMakeLists.txt](https://github.com/ptitSeb/box64/blob/2f130fab1d6e1a4ee8a71dc60cfdfcc839ad192a/tests/CMakeLists.txt) 为准，判定遵循 [runTest.cmake](https://github.com/ptitSeb/box64/blob/2f130fab1d6e1a4ee8a71dc60cfdfcc839ad192a/runTest.cmake)。

| 项目 | 契约 |
|---|---|
| 变体 | xta64 兼容层按 Linux ARM64/glibc 启用 `BOX32` 构建，选上游非 Android 的 64 位与 32 位 Linux 分支；不因宿主是 Android 而换成 bionic 的 `_android` 测试件 |
| 集合 | 64 位 34 项（`tests/test01` 至 `test35`，上游停用 `test14`）与 32 位 24 项（`tests32/test01` 至 `test28`，含 `arpl_32bits` 与 `conditionalThreads_32bits_nocosim`） |
| 覆盖 | 启动与 syscall、参数、整数/浮点/SIMD、32 位段/BCD/ARPL/x87、线程/TLS、fork、信号/longjmp、上下文、装载与多次 `dlopen`、锁、页边界 |
| 输入 | 原 ELF、测试库及参考文本；不改测试体、输出或按失败删项 |
| 参数 | 保留原参数与各项 FASTROUND、FASTNAN、SYNC_ROUNDING、AVX、X87DOUBLE 等设置；库路径映射到测试输入目录 |
| 判定 | BOX64_LOG=0、BOX64_NOBANNER=1、BOX64_DYNACACHE=0；退出码为 0，stdout 按上游规则与参考文件一致；stderr 独立保存 |
| 执行链 | 同一冻结 APK、runsc、xta64 与输入，经现有 binfmt 和执行端实际执行；运行资源只来自 APK assets API |

`@box64_src` 由 `MODULE.bazel`（`remote_deps.archive`）固定拉取官方发布归档，xta64 兼容层与测试集都来自同一提交。测试入口直接消费 Bazel 规则 `@box64_src//:official_tests_manifest`（34 项 64 位清单）、`@box64_src//:official_tests32_manifest`（24 项 32 位清单，均在构建期解析只读 `tests/CMakeLists.txt` 并由宿主单测锁死）以及 `@box64_src//:official_tests_data` / `@box64_src//:official_tests32_data`，按原版 `runTest.cmake` 语义执行退出码与逐字节参考输出判定，不依赖宿主 CMake/CTest，不手工维护第二份清单，不编译另一份 Box64。原生 DBT 探针、性能跑分和 ARM64 baseline 均不能折算为官方测试集通过。

## 运行

只需 adb 与已安装的产品 APK（宿主 CLI `devtools` 与测试清单/数据均由 Bazel 自动提供，无需安装 CMake/CTest）。归档中的原测试 ELF、`x64lib` 与 `x86lib` 是普通 rootfs 输入；xta64 loader 与 A64 运行库来自已安装 APK。

入口先正常打开已安装 App 的主界面并保持前台（原因见[测试](overview.md#设备规则)），不修改电源策略。

```sh
# 只求值并查看完整上游清单，不连接设备（支持 --arch 64|32|all）
bazel run //tests/device -- box64 --arch all --list

# 每项独立容器，顺序执行 64 位（默认 34 项）、32 位（--arch 32，24 项）或全部（--arch all，58 项）；不安装 APK
bazel run //tests/device -- box64 --arch all --serial <设备序列号>
```

结果目录默认是 `tests/build/reports/box64-<时间>`，也可用 `--report <新目录>` 指定。`manifest.json` 保存上游清单与环境变量，`logs/<测试名>/` 保存实际 OCI 配置及原始 `stdout`/`stderr`，`summary.json` 汇总每项结果：只有退出码为 0、stdout 逐字节匹配参考输出且 `runsc list --quiet` 不再返回对应容器 ID 的项才计为通过。非零退出或参考输出不符均记失败，并继续其余测试；缺失执行与收尾失败也不能计为通过。

测试入口以每项 600 秒作为防挂起上限；这是项目入口的选择，Box64 上游没有声明该时限，也没有把它作为正确性要求。超时先中止 CLI，再通过已有 kill/delete 回收该项容器；结果仍保留为超时。正常退出由 `runsc run` 自动删除容器，整套完成后再核对容器列表中没有本轮残留。测试环境只继承上游声明的 Box64 参数和 `runTest.cmake` 设置，不继承开发机的 `BOX64_*` 或 `INTERPRETER`。测试 rootfs 放在 App 私有目录，每轮使用新目录。

## 失败归属

见 [x86_64 兼容层](../subsystems/execution/x64-compat.md#已知上游边界与失败归属)。gVisor 的 x64 测试只作主动诊断，入口见[上游测试](upstream-tests.md#x64-诊断)。
