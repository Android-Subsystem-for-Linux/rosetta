# a64 后续工作板(2026-09-30,supervisor 树形架构上线后)

状态:新架构端到端已通(arm64 busybox/x64 box64 均可跑,fork 周期 ~140-250ms,生命周期干净)。本文是后续工作的唯一索引,逐项带证据与入口。

## P0 rapid-fork 挂起/错亡家族(头号正确性待办)

**表象**:a64bench fork_loop(5 连 fork)在 ~第 3 个 fork 处高概率(4/4)挂起,父进程 wait4 永不返回。x86_64 基线时代的"fork 子进程挂起类"(docs/x64-baseline.md)与 box64 gtest abort 路径同族不同因,不要混淆。

**已有证据**(2026-09-30 真机):
- executor 在 first-pickup 后 24ms 内 `exited cleanly (125)`(rust fatal → FATAL_EXIT_CODE)。疑似 `worker.rs` 入口翻译处 `guest_memory::logical_address(cpu.pc)` 对新 fork 空间的入口 pc 返回 None(pc 未映射)——fatal 直接杀进程,父进程 wait4 因此永远等不到。
- 后续(数分钟后)sentry 侧出现 `Go fatal error: fault`(Go 内存错),疑似 close 后仍有 goroutine 读已 unmap 的共享页。
- 第 3 个 fork 恰好是首个**槽位复用**(fork#1 用过 slot3 死后,fork#3 又分到 slot3)——槽位复用是否为诱因未证(共享页按理每空间新建,但时间相关性显眼)。

**排查入口**:
- `a64shim/src/worker.rs` enter/can_fetch_first_instruction 与 logical_address 的 fatal 路径(把 fatal 换成带上下文的错误上报再观察)。
- gVisor systrap fork 的 COW 映射复制路径(第三个空间的入口页是否复制)。
- 复现:tests/bench/a64bench(musl 静态,fork_loop 5 连),`runsc run --bundle .../bench bench`,4/4 挂。

## P1 16MB 足迹访存 ~900x 病理(性能)

稳态 RMW 每访存 ~1.3µs 且随页数线性(4KB=12x、16MB=900x),读≈写。疑似每次客体访存命中某个随页数增长的结构(页填充/exceptor/窗口管理之一)。memiso 系列探针在 $CLAUDE_JOB_DIR/tmp(memiso.S/memiso2.S)。机制未定位。

## P2 x64 非确定性(沿用基线分类)

新架构下 box64 hello 多数通过,偶发 EXIT=139(与 docs/x64-baseline.md 的 fork-child 信号挂起类、box64 自杀信号仿真不致死同族)。复工入口与排障片段见该文档"复工入口"节。

## P3 遗留小项

- ~~`runsc kill`(不带 --all)信号语义~~ 已修:IContainer/ISentry.signal(signo, all) 全链路透传(2026-09-30 审查修复)。
- ContainerState 中 created→running 迁移偶见 state 查询仍回 created(不影响执行,属台账对齐)。
- 探针 JNI 随迁:tests/gum_fgs_probe 的 stageGumProbeNative 与 README 要改到 a64shim-probes crate 的 cdylib(探针剥离完成后)。
- core/pkg/sentry/platform/systrap/worker_probe.go(rosetta_probe tag)已删,阶段 5 探针治理时在 probes crate 里重建。
