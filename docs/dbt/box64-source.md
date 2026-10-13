# 官方 Box64 构建

[Box64 执行与适配](box64.md) · [资源供给](../resources/assets.md) · [构建](../development/building.md)

`third_party/box64` 是 [Box64 官方仓库](https://github.com/ptitSeb/box64)的 Git 子模块，固定提交 `ef7005d9eacc4626c20ef052e9e16b83468673ef`。源码保持原样，不维护 fork、补丁集或自有分支。

该提交来自官方 `main`，包含尚未进入 `v0.4.4` 正式 Release 和 `v0.4.5-1` 标签的浮点信号修复。

## 构建与供给

```mermaid
flowchart TB
    Official["官方 Box64 子模块<br/>固定提交 / 原始源码"] --> Build["Linux ARM64 / glibc<br/>上游 CMake Release"]
    Build --> Loader["Box64 ELF<br/>固定 interpreter 与 RPATH"]
    Files["core/assets/files<br/>运行库 / 配置 / schema"] --> Assets["core/build 下生成资源树"]
    Loader --> Assets
    Assets --> APK["APK assets"]
    APK --> API["运行时 assets API"]
    API --> Guest["只读 guest tmpfs<br/>/sys/kernel/x64loader"]
```

| 项目 | 契约 |
|---|---|
| 产品入口 | `:core` 的资源生成任务自动构建 Box64，再由 AGP 打包完整资源树；Debug、Release 共用同一份上游 Release Box64 |
| 编译目标 | Linux ARM64、glibc、通用 ARM64 dynarec；关闭未接入的 BOX32，不启用 Android/bionic 构建 |
| 工作目录 | 源码快照、上游生成代码、CMake 中间文件与 APK 资源均在 `core/build/` 下；不修改官方子模块 |
| ELF 装载 | 通过标准链接参数指定 interpreter 为 `/sys/kernel/x64loader/lib/ld-linux-aarch64.so.1`，`DT_RPATH` 为 `/sys/kernel/x64loader/lib`；不改源码行为，不在编译后重排 ELF |
| 原生运行库 | 固定 glibc `2.44-2`、libgcc-s1 `16.2.0-3`，包括 pthread 退出需要的延迟装载依赖 |
| standalone | 现有资产制备脚本使用同一构建入口刷新 `core/assets/files/x64loader`，供 `go:embed` 测试使用；版本与校验清单对应同一官方提交 |
| 运行时 | 全部载荷只经 APK assets API 装入 guest 内存文件系统；不解包为 Android 宿主资源文件 |

编译器与工具版本、官方提交、实际选项记录在资源 `REVISION`，文件内容由 `SHA256SUMS` 校验。正常增量构建复用产物；更新子模块后重新构建。KSP、Worker、gVisor、systrap 与 LISAFS 不参与此变更。

## 透明性的范围

目标是让同一份官方 Box64 在本系统中具有正常 ARM64 Linux 上的运行行为。a64shim 不直接执行 Box64 生成的原生代码，也不绕过地址、TLS、syscall 或源码一致性处理。

| 已核实的上游行为 | 本项目的处理边界 |
|---|---|
| 旧版本信号处理没有正确初始化 x86 浮点状态 | 固定提交已包含官方 [4e144ee 修复](https://github.com/ptitSeb/box64/commit/4e144ee14780b0805d4a81486b709c2eee4ed3d0)，以原版测试复验 |
| libc 包装表未提供 `sigqueue` | 记录为上游能力缺口，不自行补包装或改变 Sentry 信号语义 |
| x64 syscall 包装未映射 `clone3`，由 Box64 返回 `ENOSYS` | 记录为上游能力缺口，不据此修改 gVisor 的 ARM64 clone 接入 |
| x64 syscall 包装未映射 `execveat`，由 Box64 返回 `ENOSYS` | 记录为上游能力缺口，不改写原版测试或补自有 syscall 包装 |
| 初始化会导出 CPU 信息与 HUD 环境变量 | 保留官方行为；不能把它误算为 a64shim 修改了环境 |
| 运行资源配置使用 `BOX64_RCFILE`、`BOX64_DYNACACHE`、`BOX64_DYNACACHE_FOLDER` | 与官方自动导出的变量分别记录；Linux 对照使用相同显式配置，不把两者混为同一来源 |
| exec 包装会重新启动 Box64，并调整部分脚本/参数 | 区分上游行为与本项目的装载、exec、信号问题；未定位的失败不直接归因于上游 |
| Box64 重写 `/proc/self/maps` 时可能把匿名段的名称另起一行 | 保留原版行为；解析失败用原生 Linux 对照核实，不修改 proc 或 Box64 来掩盖差异 |
| 退出清理有固定的 5 秒保护线程，超时后以 Box64 的全局退出值强退；该值可能仍为 0 | 保留[官方计时与退出逻辑](https://github.com/ptitSeb/box64/blob/ef7005d9eacc4626c20ef052e9e16b83468673ef/src/wrapped/wrappedlibc.c#L5003-L5020)，独立分析清理耗时；验收同时检查真实进程状态、失败标记和完整覆盖，不能把强退的 0 当作全部测试通过 |

以上行为不保证对所有 x64 程序透明。原版 x64 测试用于揭示能力和性能限制；对 Box64 的透明性需要结合相同官方版本、输入与配置的 ARM64 Linux 对照核实，不能仅以测试失败名称判断归属。
