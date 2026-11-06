# Box64：x86_64 程序的执行

[文档目录](../README.md) · [运行资源](../runtime/assets.md) · [Box64 官方测试](../development/x64-validation.md)

容器里的 x86_64 ELF 由 `/sys/kernel/xta64/loader` 启动。当前 shim 产品的 `loader` 由 Box64 的 `mainobj` 兼容层加本项目 gate 构成：Box64 负责 ELF、A64 库 wrapping、Linux ABI、回调、信号和线程，shim 直接译码 x64 并生成 A64；不再使用 Box64 的解释器或 dynarec。原版 Box64 成品保留作完整功能与性能对照。

```mermaid
flowchart LR
    X["x86_64 ELF"] --> F["binfmt"]
    F --> B["/sys/kernel/xta64/loader<br/>只读 guest tmpfs"]
    B --> C["Box64 兼容层<br/>装载 / wrapping / ABI（A64 代码）"]
    B --> X["guest x64 代码"]
    C --> E["shim<br/>A64 与 x64 前端"]
    X --> E
    E <-->|"systrap"| K["Sentry"]
```

原版 Box64 成品只作只读功能与性能对照。shim 的 [x64 前端](../shim/overview.md#x86_64-前端)直接译码 x86_64；xta64 复用 Box64 的兼容层，但不把它的执行引擎作为回退。

## 资源与固定版本

xta64 的兼容层由 `third_party/box64` 固定到[上游源码](https://github.com/ptitSeb/box64/tree/e2345d735af36f7915ab861a55b489d69f2350c7)构建，A64 glibc 与 libgcc 使用固定 Debian arm64 包。上游同时提供原版测试件、参考输出与 CTest 声明，用于核对兼容行为；原版 Box64 成品不作为 shim 的执行回退。

```mermaid
flowchart TB
    Package["固定版本源码与运行库包"] --> Prepare["下载校验 / 构建 mainobj + gate<br/>适配 ELF 装载元数据"]
    Prepare --> Assets["core/assets/files/xta64<br/>Box64 / 运行库 / 配置 / 许可证"]
    Assets --> APK["AGP 直接打包静态 assets"]
    APK --> API["运行时 APK assets API"]
    API --> Guest["只读 guest tmpfs<br/>/sys/kernel/xta64"]
    Assets --> Embed["standalone 同源 go:embed"]
```

| 项目 | 契约 |
|---|---|
| 更新入口 | `fetch_assets.sh` 是开发机手动维护资源的脚本：下载并校验 A64 glibc，按固定 Box64 源码构建 mainobj + shim gate；不接入每次 APK 构建 |
| 包校验 | 原始下载 URL、版本与 SHA-256 固定；资源 `REVISION` 记录来源，`SHA256SUMS` 校验实际载荷 |
| 运行库 | 固定 glibc `2.44-2`、libgcc-s1 `16.2.0-3`，保留 pthread 退出/取消延迟装载的 `libgcc_s.so.1` 与许可证 |
| 打包与运行 | Debug、Release 共用同一 `core/assets/files` 源目录；运行时只经 APK assets API 装入 guest 内存文件系统，挂载方式见[运行资源挂载](../runtime/assets.md#运行资源挂载) |

更新成品时核对通用 Linux ARM64/glibc 构建选项、ELF 装载段和完整原生依赖。Winlator、MiceWine、bionic 等专用构建不当作通用 Linux 成品替换；nightly 不冒充正式发布版。需要上游修复时升级到包含它的通用发布成品，不为单个缺陷恢复自维护构建。

## 装载适配

`loader` 的 interpreter 设为 `/sys/kernel/xta64/lib/ld-linux-aarch64.so.1`，`DT_RPATH` 设为同目录；构建保留 Box64 的兼容层而替换执行入口。wrapped A64 库由 shim 的 A64 前端执行，x64 未 wrapped 库由 Box64 装载器处理，不使用 x64 动态链接器或 x64 glibc。Box64 包装 x64 `execve` 时会直接以空环境重启 A64 `loader`，因此原生库必须在空环境下也能装载，不靠注入 guest 的 `LD_LIBRARY_PATH`。guest 自己的库搜索变量保留原值。

Box64 把生成代码与管理数据放进同一块可执行分配（[布局](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/dynarec/dynarec_native.c#L759-L784)、[RWX 分配](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/custommem.c#L1780-L1838)）。修改同页数据不等于修改指令；执行端按 guest 的 cache 维护与源码一致性契约处理，不信任或跳过 Box64 身份。

## 已核实的上游行为

目标是同一 Box64 成品在本系统中具有它在普通 ARM64 Linux 上的行为，不要求替 Box64 补齐 x64 Linux 语义。以下行为对应当前固定成品，均由源码和实际执行确认。

| 行为 | 依据 |
|---|---|
| 信号浮点状态缺陷：信号处理保留旧 XMM、入口不清空模拟 XMM | [浮点现场](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/libtools/signals.c#L677)；上游已[修复](https://github.com/ptitSeb/box64/commit/4e144ee14780b0805d4a81486b709c2eee4ed3d0)，现用成品未包含 |
| clone 回调重复释放线程模拟状态，子进程 double free / SIGABRT | [clone 回调](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L4343-L4365)中 `thread_set_emu(NULL)` 已[释放](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/libtools/threads.c#L183-L197)对象后再次 `FreeX64Emu`；[主分支](https://github.com/ptitSeb/box64/blob/ef7005d9eacc4626c20ef052e9e16b83468673ef/src/wrapped/wrappedlibc.c#L4906-L4911)已删除第二次调用 |
| 部分 libc 符号与 raw syscall 缺失（`sigqueue`、`clone3`、`execveat` 等） | [包装表](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc_private.h)、[syscall 分派](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/emu/x64syscall.c) |
| raw fcntl 固定返回 0；flags 转换额外加 O_LARGEFILE | [raw fcntl](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/emu/x64syscall.c#L1192)、[flags 转换](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L814) |
| raw clone 从 R9 读 TLS（x64 约定为 R8）并移除 CLONE_SETTLS | [源码](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/emu/x64syscall.c#L701) |
| 默认信号处理把模拟 SIG_DFL 转成 abort；备用栈未完整判断当前栈及下界 | [默认处理](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/libtools/signals.c#L83)、[备用栈](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/libtools/signals.c#L196) |
| p_align=0 的 ELF 装载下溢；exec 格式预读产生额外文件事件；初始化注入环境变量 | [ELF 装载](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/elfs/elfloader.c#L318)、[exec 预读](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L2798)、[环境注入](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/os/sysinfo.c#L171) |
| proc 路径、ptrace 寄存器、mprotect 加 PROT_READ、semctl 结果回写差异 | [proc](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L2053)、[ptrace](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L4093)、[mprotect](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L3742)、[semctl](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L4069) |
| 退出清理带固定强退计时 | 判定同时核对真实退出状态、GTest 失败标记和完整覆盖，不把强退的 0 当作通过 |

项目显式配置 `BOX64_RCFILE`、`BOX64_DYNACACHE`、`BOX64_DYNACACHE_FOLDER`；Box64 初始化另导出 CPU 信息与 HUD 环境变量，两者分别记录。

## 失败归属

| 情况 | 处理 |
|---|---|
| 本系统改变了同一 Box64 在普通 ARM64 Linux 上的行为 | 修复本系统 |
| 当前 Box64 成品自身的缺口（上表） | 记录边界，不维护补丁或 fork，不修改原版测试 |
| 尚未定位 | 保留失败，不归给 Box64，也不计为通过 |

归因绑定成品的实际版本、输入和配置，需要源码与实际执行证据，必要时做同版本 ARM64 Linux 对照；其他 Box64 提交的诊断不直接套用。源码中存在某个缺陷，不等于它解释了所有相关失败或超时。
