# x86_64 程序与 Box64 兼容层

[文档目录](../README.md) · [xta64 与跨 ISA 调用](xta64.md) · [/dev/shim 执行接口](execution-device.md) · [Box64 官方测试](../testing/x64-validation.md) · [术语表](../guide/glossary.md)

**容器里的 x86_64 ELF 由 `/mnt/asl/opt/xta64/boot` 启动。`boot` 由 Box64 的 `mainobj` 兼容层加本项目的 Rust crate `xta64` 构成，经 [/dev/shim](execution-device.md) 进入 x64：Box64 负责 ELF、A64 库 wrapping、Linux ABI、回调、信号和线程，shim 直接译码 x64 并生成 A64，不使用 Box64 的解释器或 dynarec。**

本专题有三页：本页说明兼容层的构成、资源与失败归属；[xta64](xta64.md) 说明执行循环、跨 ISA 切换与直接调用；[/dev/shim](execution-device.md) 是普通 A64 程序进入 x64 的接口契约。指令翻译见 [x64 前端](../shim/x64/overview.md)。

```mermaid
flowchart LR
    X["x86_64 ELF"] --> F["binfmt"]
    F --> B["/mnt/asl/opt/xta64/boot<br/>decorfs 只读资源挂载"]
    B --> C["Box64 兼容层<br/>装载 / wrapping / ABI（A64 代码）"]
    B --> X["guest x64 代码"]
    C --> E["shim<br/>A64 与 x64 前端"]
    X --> E
    E <-->|"systrap"| K["Sentry"]
```

原版 Box64 成品只作只读的功能与性能对照，不是 shim 的执行回退。

## 资源与固定版本

xta64 的兼容层由 `3rdparty/box64` 固定到上游正式版 [v0.4.4](https://github.com/ptitSeb/box64/releases/tag/v0.4.4) 的提交 `2f130fab1d6e1a4ee8a71dc60cfdfcc839ad192a` 构建，A64 glibc 与 libgcc 使用固定 Debian arm64 包。上游同时提供原版测试件、参考输出与 CTest 声明，用于核对兼容行为。

```mermaid
flowchart TB
    Package["固定版本源码与运行库包"] --> Prepare["//guest/xta64:payload<br/>Bazel 编译 Box64 + Rust 入口<br/>xta64-elf-patch 适配 ELF 元数据"]
    Package --> Sysroot["@guest_sysroot<br/>glibc / 加载器 / libgcc / 许可证"]
    Prepare --> Stage["//app:rosetta_*"]
    Sysroot --> Stage
    Stage --> Assets["APK assets/mnt/opt/xta64<br/>boot / 配置 / 许可证"]
    Stage --> RunAssets["APK assets/mnt/opt/glibc<br/>glibc / 加载器 / libgcc"]
    Assets --> API["运行时 APK assets API"]
    RunAssets --> API
    API --> Guest["decorfs 只读资源挂载<br/>/mnt/asl/opt"]
    Stage --> Embed["standalone 同源 go:embed"]
```

| 项目 | 契约 |
|---|---|
| 构建入口 | `//guest/xta64:payload` 随每次 APK 构建汇入 `//app:rosetta_*`：Bazel 直接编译只读 `3rdparty/box64` 与 Rust 入口，并打包 Box64 配置与许可证；`@guest_sysroot` 从 `MODULE.bazel` 固定的 Debian ARM64 包提取 A64 glibc、动态加载器与 libgcc |
| 包校验 | Debian 包的版本与 SHA-256 固定在 `MODULE.bazel`，不符即构建失败；两份 `SHA256SUMS` 各列出本组件的实际载荷 |
| 运行库 | 固定 glibc `2.44-2`、libgcc-s1 `16.2.0-3`，保留 pthread 退出/取消延迟装载的 `libgcc_s.so.1` 与许可证；guest 中位于 `/mnt/asl/opt/glibc/lib/`，xta64 不再自带一份 |
| 打包与运行 | Debug、Release 共用同一拍平后的 `assets/mnt/opt/` 布局（由各目录隐藏 `.metadata` 声明 `+x` 与符号链接）；运行时通过统一资源根在 guest 只读挂载，挂载方式见[运行资源挂载](../runtime/assets.md#运行资源挂载) |

更新资源时同时核对固定源码、构建配置、ELF 装载信息和运行库依赖；Box64 版本以 `3rdparty/box64` 的子模块提交为准，运行库版本以 `MODULE.bazel` 的 Debian 包声明为准。原版 Box64 对照与 xta64 loader 是不同产物，不能互换。

## 装载适配

`boot` 的 interpreter 设为 `/mnt/asl/opt/glibc/lib/ld-linux-aarch64.so.1`，`DT_RPATH` 设为同目录；两者由 `//tools/xta64-elf-patch` 在链接后就地写入只读槽位与 `PT_DYNAMIC` 并硬断言零 `libc++.so.1` 依赖，不依赖宿主 `patchelf` 也不改变 `PT_LOAD` 段布局。构建保留 Box64 的兼容层而替换执行入口。wrapped A64 库由 shim 的 A64 前端执行，x64 未 wrapped 库由 Box64 装载器处理，不使用 x64 动态链接器或 x64 glibc。

Box64 包装 x64 `execve` 时会直接以空环境重启 A64 `boot`，因此原生库必须在空环境下也能装载，不靠注入 guest 的 `LD_LIBRARY_PATH`。guest 自己的库搜索变量保留原值。

## 已核实的上游行为

兼容层决定装载、库调用与 x64 系统调用转换的行为；shim 决定指令翻译和恢复。遇到错误时，不能仅按异常出现在哪个进程判断归属。

| 范围 | 当前边界 |
|---|---|
| x64 `clone3` | 固定 Box64 的分派返回 ENOSYS（功能未实现），不能用 A64 的 clone3 结果代替 |
| 信号与向量状态 | 尚未获得通过的完整 YMM 信号现场探针，见[验收缺口](../results/acceptance.md#覆盖边界) |
| 系统调用、库符号与 ELF 特殊形态 | 以固定兼容层实际支持为准；通过官方测试不代表完整 Linux ABI |
| 指令与内存语义 | 完整 AVX/AVX2、x86 普通访存顺序等限制见 [x64 前端](../shim/x64/overview.md) |

ABI 是程序与库或内核之间的二进制调用约定，包括参数、寄存器、结构布局和返回值。当前源码可从[系统调用分派](../../3rdparty/box64/src/emu/x64syscall.c)、[库包装表](../../3rdparty/box64/src/wrapped/wrappedlibc_private.h)和[信号处理](../../3rdparty/box64/src/libtools/signals.c)核对。

## 失败归属

| 情况 | 处理 |
|---|---|
| 本系统改变了同一 Box64 在普通 ARM64 Linux 上的行为 | 修复本系统 |
| 固定 Box64 兼容层自身的缺口 | 记录边界，不维护补丁或 fork，不修改原版测试 |
| 尚未定位 | 保留失败，不归给 Box64，也不计为通过 |

归因绑定成品的实际版本、输入和配置，需要源码与实际执行证据，必要时做同版本 ARM64 Linux 对照；其他 Box64 提交的诊断不直接套用。源码中存在某个缺陷，不等于它解释了所有相关失败或超时。
