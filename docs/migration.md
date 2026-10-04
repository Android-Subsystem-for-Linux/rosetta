# 重构与验收

当前权威设计为 [a64shim v2 重构计划](a64shim-v2-dbt-plan.md)。Gum 代码与构建件保存在本地备份,当前产品构建改用纯 Rust DBT。历史 Gum 探针记录不作为新引擎的正确性证明。

## 构建与接线

- Android 构建由 Gradle、CMake、Corrosion、UniFFI 与 gomobile 组成;仍只生成一份 Go 共享库 libgojni.so。
- isa/translate 禁止 unsafe;原生效果集中在 arena::mem、abi::shm、runtime::{asm,signal,sys}。
- systrap 原版协议不变;宿主接线为 S1–S6。此前 MM/Kernel 写入通知已撤回；代码一致性在执行端及树外宿主边界补齐。
- gVisor 变动保持最小,分别本地提交;具体 binfmt/xattr 实现留在 core 树外扩展。第三方分支不推送。
- Supervisor 唯一产品 FGS,组件选择只属于 Kotlin;sentry 真实重要绑定其子 worker。

## 验收顺序

整体实现完成前只编译。完成后统一检查:

1. safe 模块测试和 Miri、clang 编码核对及 ARM64 执行差分。
2. 4 KiB Android worker 的完整现场、逻辑地址、栈保护、零 syscall 中断、线程迁移、代码改写/别名/跨 worker 一致性、死亡回收和 ART/Go 信号共存。
3. 短循环、指针追逐、SIMD、成对/原子/排他、动态分支和 syscall 性能。使用相同负载/设备,区分冷翻译、磁盘缓存和热缓存。
4. baseline 至少 229/255,留存通过清单逐项零回退。基准清单与测试件哈希在 .tools/backups/a64shim-v2-20261001/baseline-manifest.json。
5. 两个 worker 长时运行 72h,检查进程退出、tombstone 和缓存/资源增长。

模拟器结果与真实设备结果分别记录;编译成功不等于正式执行路径通过。x64 不纳入本轮,须用户另行授权。
