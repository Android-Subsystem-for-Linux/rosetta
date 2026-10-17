# Box64 成品资源

[Box64 执行](box64.md) · [资源供给](../resources/assets.md) · [APK 构建](../development/building.md)

产品使用 Debian 的通用 ARM64 预编译成品 `box64_0.4.3-3+dfsg-1_arm64.deb`。`third_party/box64` 子模块固定到对应的[上游源码基线](https://github.com/ptitSeb/box64/tree/e2345d735af36f7915ab861a55b489d69f2350c7)，提供原版测试件、参考输出与 CTest 声明，并用于核对版本行为。项目不维护 Box64 fork、补丁集或产品编译任务；[官方测试入口](../development/x64-validation.md)只读取子模块。

## 制备与供给

```mermaid
flowchart TB
    Package["固定版本预编译包"] --> Prepare["下载 / SHA-256 校验<br/>适配 ELF 装载元数据"]
    Prepare --> Assets["core/assets/files/x64loader<br/>Box64 / 运行库<br/>配置 / 许可证"]
    Assets --> APK["AGP 直接打包静态 assets"]
    APK --> API["运行时 APK assets API"]
    API --> Guest["只读 guest tmpfs<br/>/sys/kernel/x64loader"]
    Assets --> Embed["standalone 同源 go:embed"]
```

| 项目 | 契约 |
|---|---|
| 更新入口 | `fetch_assets.sh` 是开发机手动维护资源的脚本，只下载成品；不接入 APK 构建，不编译 Box64 |
| 包校验 | 原始下载 URL、版本与 SHA-256 固定；资源 `REVISION` 记录来源，`SHA256SUMS` 校验实际载荷 |
| ELF 适配 | 从原始包开始，将 interpreter 设为 `/sys/kernel/x64loader/lib/ld-linux-aarch64.so.1`、`DT_RPATH` 设为同目录；不改变可执行代码，不依赖注入 `LD_LIBRARY_PATH` |
| 运行库 | 固定 glibc `2.44-2`、libgcc-s1 `16.2.0-3`，保留 pthread 退出/取消的延迟依赖与许可证 |
| 产品打包 | Debug、Release 都直接打包同一 `core/assets/files` 资源源目录；没有 Docker/CMake Box64 构建或生成资源副本 |
| 运行时 | 只经 APK assets API 装入 guest 内存文件系统，不解包为 Android 宿主资源文件 |

更新成品时核对通用 Linux ARM64/glibc 构建选项、ELF 装载段和完整原生依赖。Winlator、MiceWine、bionic 等专用构建不自动当作通用 Linux 成品替换；nightly 也不冒充正式发布版。

现用成品保留[上游已修复的浮点信号缺陷](https://github.com/ptitSeb/box64/commit/4e144ee14780b0805d4a81486b709c2eee4ed3d0)。升级时选择包含所需修复的通用发布成品并复验，不为单个缺陷恢复自维护构建。

## 透明性的范围

目标是让同一 Box64 成品在本系统中具有正常 ARM64 Linux 上的运行行为。a64shim 不直接执行 Box64 生成的原生代码，也不绕过地址、TLS、syscall 或源码一致性处理。

| 已核实的上游行为 | 本项目的处理边界 |
|---|---|
| 当前版本的信号浮点状态缺陷 | 接受并记录，不自行补丁或因原版测试失败而更改 Sentry 信号语义 |
| clone 回调回收线程模拟状态时重复释放 | 保留原版；官方主分支已删除第二次释放，不在本项目维护修复 |
| libc 包装表缺少 `sigqueue`；x64 syscall 包装缺少 `clone3`、`execveat` | 保留成品能力边界，不替 Box64 扩充包装或修改原版测试 |
| 初始化导出 CPU 信息与 HUD 环境变量 | 与本项目显式配置的 `BOX64_RCFILE`、`BOX64_DYNACACHE`、`BOX64_DYNACACHE_FOLDER` 分别记录 |
| exec 包装重启 Box64，并调整部分脚本和参数 | 区分上游行为与本项目的装载、exec、信号问题；未定位失败不直接归因于上游 |
| 退出清理带固定的强退计时 | 同时检查真实退出状态、GTest 失败标记和完整覆盖，不把强退的 0 当作全部测试通过 |

归因始终绑定成品的实际版本、输入和配置。其他 Box64 提交的诊断不能直接套用到当前成品；需要时做同版本 ARM64 Linux 对照。x64 不要求达到 ARM64 的通过率，但本系统造成的运行差异必须修复。

重复释放已同时核对[现用版本的 clone 回调](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L4343-L4365)、[线程状态析构](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/libtools/threads.c#L183-L197)及成品机器码：`thread_set_emu(NULL)` 已释放该对象，回调仍以局部指针再次调用 `FreeX64Emu`。[官方主分支](https://github.com/ptitSeb/box64/blob/ef7005d9eacc4626c20ef052e9e16b83468673ef/src/wrapped/wrappedlibc.c#L4906-L4911)移除了第二次调用。此缺陷是源码事实；没有捕获实际挂起位置前，不能把所有 fork 超时直接归给它。
