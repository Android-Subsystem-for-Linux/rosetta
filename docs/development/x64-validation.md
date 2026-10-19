# Box64 官方测试

[验收契约](validation.md) · [已知能力边界](../dbt/box64-assets.md#透明性的范围) · [x64 性能](../dbt/x64-performance.md)

**x64 用 Box64 官方测试集验收；gVisor x64 只保留主动诊断能力。**

```mermaid
flowchart TB
    A["ARM64 验收"] --> G["gVisor 原版 256 项<br/>同产物零回退"]
    X["x64 验收"] --> T["对应成品版本的<br/>Box64 官方测试集"]
    T --> P["现有 binfmt / assets API<br/>Sentry / a64shim"]
    P --> R["原退出码 + 原参考输出<br/>完整测试清单"]
    D["主动诊断"] -.-> V["gVisor x64 runner<br/>不纳入默认队列和验收门槛"]
```

## 跑什么、怎样算通过

采用与[当前 Box64 成品](../dbt/box64-assets.md)对应的上游清单，参数以 [CMakeLists.txt](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/CMakeLists.txt#L1587) 为准，判定遵循 [runTest.cmake](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/runTest.cmake)。

| 项目 | 契约 |
|---|---|
| 变体 | 产品是 Linux ARM64/glibc Box64，选上游非 Android 的 x64 分支；不因宿主是 Android 而换成 bionic 的 `_android` 测试件 |
| 集合 | 34 项：32 个启用的编号测试、xsave_xrstor、mmx；test14/AppImage 是上游已注释项，BOX32 未接入 |
| 覆盖 | 启动与 syscall、参数、整数/浮点/SIMD、线程/TLS、fork、信号/longjmp、上下文、装载、锁、页边界 |
| 输入 | 原 ELF、测试库及参考文本；不改测试体、输出或按失败删项 |
| 参数 | 保留原参数与各项 FASTROUND、FASTNAN、SYNC_ROUNDING、AVX、X87DOUBLE 等设置；库路径映射到测试输入目录 |
| 判定 | BOX64_LOG=0、BOX64_NOBANNER=1；退出码为 0，stdout 按上游规则与参考文件一致；stderr 独立保存 |
| 执行链 | 同一冻结 APK、runsc、Box64 与输入，经现有 binfmt 和 a64shim 实际执行；运行资源只来自 APK assets API |

`third_party/box64` 是官方仓库的只读子模块，提交必须与产品 `REVISION` 中的源码版本一致。测试入口让 CMake 直接求值上游测试声明（包括条件、扩展测试与环境变量），由原版 `runTest.cmake` 执行退出码和逐字节输出判定，不手工维护第二份清单，不编译另一份 Box64。原生 DBT 探针、性能跑分和 ARM64 baseline 均不能折算为这 34 项通过。

## 已验证的产物

| 项目 | 结果 |
|---|---|
| 环境 | Redmi 22101317C 真机，API 34、4 KiB 页，debug APK |
| 完整集合 | 最终APK的34项双边完整配对及重点六项各五对，共128次通过，零失败、零超时；原退出码为0，stdout逐字节匹配上游参考 |
| 执行 | 原版 Linux x64 ELF、原参数与环境变量，顺序执行；结束后容器与物理 Worker 均无残留 |

APK、runsc、Box64提交与输入指纹集中在[复现附录](measurements.json)的“Box64官方测试最终产物对照”。成绩只属于该记录的安装产物；较早独立结果在附录另行标明。当前同产物的34项原生/产品对照及重点复测见[官方测试性能](../dbt/box64-tests-performance.md)，性能数据仍保留原退出码和参考判定。

## 运行

需要 Python 3.9 及以上、CMake/CTest 3.22 及以上、adb、已安装产品与 Mac runsc。子模块的原测试 ELF 和 `x64lib` 是普通 rootfs 输入；Box64 本体与原生运行库仍来自已安装 APK。入口核对实际安装 APK 内的全部 x64loader 资源与仓库资源一致，并保留 APK 副本和 SHA-256。

入口先正常打开已安装App的主界面，保留启动回执并记录该运行条件。Redmi真机上曾观察到覆盖安装后后台执行线程停滞且不消耗CPU，打开主界面后同一进程恢复，根因尚未定位。整套测试期间保持该前台条件，不修改电源策略。该前提不代表框架的后台服务生命周期已经完成验证；停滞或超时原记录不能改写为通过。

```sh
git submodule update --init third_party/box64
(cd core && go build -o ../tests/build/runsc ./cmd/runsc)

# 只求值并查看完整上游清单，不连接设备
python3 tests/box64/runner.py --list

# 每项独立容器，顺序执行完整 34 项；不安装 APK
python3 tests/box64/runner.py --device <设备序列号>
```

默认结果目录是 `tests/build/box64/runs/<时间>`，也可用 `--result-dir <新目录>` 指定。`manifest.json` 保存 CTest 原命令和环境变量，`freeze.json` 绑定 APK、runsc、子模块、全部测试输入与设备，`logs/<测试名>/` 保存实际 OCI 配置、原始 stdout/stderr、退出码和容器收尾结果，`junit.xml` 与 `summary.json` 保存完整判定。非零退出或参考输出不符均记失败，并继续其余测试；缺失执行与收尾失败也不能计为通过。

测试入口以每项 600 秒作为防挂起上限；这是项目入口的选择，Box64 上游没有声明该时限，也没有把它作为正确性要求。超时先中止 CLI，再通过已有 kill/delete 回收该项容器；结果仍保留为超时。正常退出由 `runsc run` 自动删除容器，整套完成后再核对容器列表中没有本轮残留。测试环境只继承上游声明的 Box64 参数和 `runTest.cmake` 设置，不继承开发机的 `BOX64_*` 或 `INTERPRETER`。测试 rootfs 放在 App 私有目录，每轮使用新目录；运行期间禁止安装 APK。

## 失败归谁处理

| 情况 | 处理 |
|---|---|
| 本系统改变了同一 Box64 的正常 ARM64 Linux 行为 | 修复本系统 |
| 当前 Box64 成品自身存在缺口 | 记录边界，不维护补丁或 fork |
| 尚未定位 | 保留失败，不能直接归给 Box64，也不能计为通过 |

归因需要源码、实际执行证据，必要时加同版本 ARM64 Linux 对照。已有 gVisor x64 的 186/256 结果及逐项事实放在[诊断矩阵](x64-failures.md)，不作为验收积压；主动运行入口见[上游 runner](upstream-tests.md#x86_64-诊断)。
