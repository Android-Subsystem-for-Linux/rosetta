# Box64 官方测试

[验收契约](validation.md) · [x86_64 兼容层](../subsystems/execution/x64-compat.md) · [验收结果](../results/acceptance.md#box64-官方测试) · [术语表](../guide/glossary.md)

**x64 用 Box64 官方测试集验收；gVisor x64 只保留主动诊断能力。**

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
| 变体 | xta64 兼容层按 Linux ARM64/glibc 构建，选上游非 Android 的 x64 分支；不因宿主是 Android 而换成 bionic 的 `_android` 测试件 |
| 集合 | 34 项：test01 至 test35 中上游停用 test14；BOX32 未接入 |
| 覆盖 | 启动与 syscall、参数、整数/浮点/SIMD、线程/TLS、fork、信号/longjmp、上下文、装载、锁、页边界 |
| 输入 | 原 ELF、测试库及参考文本；不改测试体、输出或按失败删项 |
| 参数 | 保留原参数与各项 FASTROUND、FASTNAN、SYNC_ROUNDING、AVX、X87DOUBLE 等设置；库路径映射到测试输入目录 |
| 判定 | BOX64_LOG=0、BOX64_NOBANNER=1、BOX64_DYNACACHE=0；退出码为 0，stdout 按上游规则与参考文件一致；stderr 独立保存 |
| 执行链 | 同一冻结 APK、runsc、xta64 与输入，经现有 binfmt 和执行端实际执行；运行资源只来自 APK assets API |

`3rdparty/box64` 是官方仓库的只读子模块，xta64 兼容层与测试集都来自同一提交。测试入口让 CMake 直接求值上游测试声明（包括条件、扩展测试与环境变量），由原版 `runTest.cmake` 执行退出码和逐字节输出判定，不手工维护第二份清单，不编译另一份 Box64。原生 DBT 探针、性能跑分和 ARM64 baseline 均不能折算为这 34 项通过。

## 运行

需要 CMake/CTest 3.22 及以上（由 `@ndk_tools` 提供）、adb 与已安装的产品 APK；宿主 CLI `devtools` 由入口经 `//devtools/cli:devtools` 构建。子模块的原测试 ELF 和 `x64lib` 是普通 rootfs 输入；xta64 loader 与 A64 运行库来自已安装 APK。

入口先正常打开已安装 App 的主界面并保持前台（原因见[测试](overview.md#设备规则)），不修改电源策略。

```sh
git submodule update --init 3rdparty/box64

# 只求值并查看完整上游清单，不连接设备
bazel run //tools/device -- box64 -list

# 每项独立容器，顺序执行完整 34 项；不安装 APK
bazel run //tools/device -- box64 -serial <设备序列号>
```

结果目录默认是 `tests/build/reports/box64-<时间>`，也可用 `-report <新目录>` 指定。`manifest.json` 保存 CTest 原命令和环境变量，`logs/<测试名>/` 保存实际 OCI 配置，`junit.xml` 保存 CTest 的原始 stdout/stderr 与判定，`summary.json` 汇总每项结果：只有 CTest 通过且 `runsc list --quiet` 不再返回对应容器 ID 的项才计为通过。非零退出或参考输出不符均记失败，并继续其余测试；缺失执行与收尾失败也不能计为通过。

测试入口以每项 600 秒作为防挂起上限；这是项目入口的选择，Box64 上游没有声明该时限，也没有把它作为正确性要求。超时先中止 CLI，再通过已有 kill/delete 回收该项容器；结果仍保留为超时。正常退出由 `runsc run` 自动删除容器，整套完成后再核对容器列表中没有本轮残留。测试环境只继承上游声明的 Box64 参数和 `runTest.cmake` 设置，不继承开发机的 `BOX64_*` 或 `INTERPRETER`。测试 rootfs 放在 App 私有目录，每轮使用新目录。

## 失败归属

见 [x86_64 兼容层](../subsystems/execution/x64-compat.md#已知上游边界与失败归属)。gVisor 的 x64 测试只作主动诊断，入口见[上游测试](upstream-tests.md#x86_64-诊断)。
