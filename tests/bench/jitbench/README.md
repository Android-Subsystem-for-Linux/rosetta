# jitbench：JIT 式代码改写的四路对照

同一份 `jit.c` 分别编译为 A64 静态 ELF 与 x64 glibc ELF，在 A64 原生、shim A64、原版 Box64、shim x64 四条路径上运行相同轮数，比较每轮墙钟。用于测量**撤销与链接路径**：代码改写后的发现、撤销与重编，以及调用/返回的分派。

| 模式 | 每轮工作 | 主要测量 |
|---|---|---|
| `call` | 调用一次只含 MOV 与 RET 的函数 | 调用与返回的分派 |
| `stable` | 调用一次 MOV、14 条加一与 RET 的函数 | 分派、链接与函数体 |
| `patch` | 原地改写同一函数的立即数后调用 | 撤销、重编与重新准入 |
| `emit` | 在 64 个槽位中轮换写入新函数后调用 | 新代码的发现与编译 |

A64 每次改写后按 libgcc `__clear_cache` 的顺序维护缓存（DC CVAU、DSB、IC IVAU、DSB、ISB），不用 `__builtin___clear_cache`：Zig 0.16 的 compiler-rt 在 IC 之后缺少 DSB，真机上会执行旧指令。x64 依 ISA 规则写后直接调用。结果不符时以非零状态退出。

```bash
zig cc -target aarch64-linux-musl -static -O2 tests/bench/jitbench/jit.c -o tests/build/jitbench/jit-a64
zig cc -target x86_64-linux-gnu.2.28 -O2 tests/bench/jitbench/jit.c -o tests/build/jitbench/jit-x64-glibc
```

运行：`jit MODE ITERATIONS`，输出 `mode=… iterations=… ns_per_iter=… checksum=…`。A64 原生直接执行；原版 Box64 用同机的 A64 loader/glibc 执行 `box64 ./jit-x64-glibc`；shim 两路把两个 ELF 放进 rootfs，经 [hosted-tests](../../../shim/tools/hosted-tests/README.md) 运行 `/jit-a64` 与 `/rosetta /jit-x64-glibc`。四路使用同一 CPU 掩码（性能结论用两颗大核 `c0`）与 release peer。
