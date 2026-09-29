# a64bench:rosetta a64 性能对账基准

分解式微基准,musl 静态自包含,同一份二进制既能直接在 adb shell 原生跑,也能作为客体在 rosetta 沙箱里跑,两边数字直接相除得到各维度损失。

维度:整数 ALU(cpu_int ×2 遍)、NEON(cpu_simd ×2)、顺序访存(mem_seq 1MB×4;rmw_64k/256k/1m)、系统调用握手(syscall_null=getpid ×20000)、fork 生命周期(fork_loop ×5)、页填充(page_touch 256MB×3)。

## 构建(macOS 宿主,aarch64 musl 静态)

```sh
rustup target add aarch64-unknown-linux-musl   # 一次性
cd tests/bench/a64bench
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=$(rustc --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin/rust-lld \
  cargo build --release --target aarch64-unknown-linux-musl
# 产物:target/aarch64-unknown-linux-musl/release/a64bench
```

(macOS 默认 cc 不能当 musl 链接器,必须用 rust-lld;LLD 报 GNU-ld 专属选项错误即此问题。)

## 运行

原生侧:

```sh
adb push target/aarch64-unknown-linux-musl/release/a64bench /data/local/tmp/
adb shell /data/local/tmp/a64bench
```

沙箱侧:把同一二进制放进客体 rootfs(tests/upstream 的 arm64 rootfs  staging 同款路径),经 runsc 在容器内执行,比对同名指标。建议沙箱侧加 120s 超时;fork_loop 可能撞上已知非确定性挂起,届时 fork/页填充数字取自 asm 版交叉验证轮。

## 2026-09-29 基线数字(重构前)

整数 ≈1.0-1.6x;NEON ≈8.5x;小足迹 RMW 5-12x;16MB 足迹 RMW ≈900x(病理);getpid ≈1600x(206µs);fork ≈3100x(770ms);页填充 ≈16x。重构后复跑对账,fork 地板(AMS 进程创建主导)与翻译税分开陈述。
