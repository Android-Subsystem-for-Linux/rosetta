# 普通 A64 程序的 Hosted 设备诊断

本工具把**Go Sentry/appfs**与新的 Rust `Executor` 接起来，走现有 rootfs、VFS、普通文件、`execve`/ELF 装载和完整 gVisor task 路径。输入是调用者准备好的 rootfs 与命令；更换程序、参数和目录不修改框架，也不给 Rust 传 guest 代码或程序专用参数。

```bash
bash shim/tools/hosted-tests.sh SERIAL \
  tests/build/reports/shim-hosted-program-a78 \
  /absolute/path/to/a64-rootfs 80 -- /bin/busybox true
```

需要设备可执行的 A64 Android Rust peer、Go/NDK 工具链，以及 rootfs 中真实存在的 A64 ELF。rootfs 的解释器和依赖库由调用者提供，工具不静默补装或替换。`80` 是设备 CPU 亲和性掩码，可省略。需要给定 guest 环境时，在 `--` 前重复传 `--env NAME=VALUE`；它只构造进程环境，不替换程序参数。`--remote-dir /data/local/tmp/rosetta-shim-hosted.NAME` 复用设备目录并保留 dataDir，供跨进程暖缓存验证，调用方最终回收该目录；`--env SHIM_LOG=debug` 让独立 peer 输出缓存命中等冷路径诊断，性能运行不启用。默认 60 秒控制 child 取消及 guest 等待，完整程序需要更久时在 `--` 前传 `--timeout 10m` 等 Go 时长；诊断 Sentry 自身 CPU 时直接调用设备上的 `hosted-probe -cpuprofile PATH`（`go tool pprof` 读取，只覆盖 Go 进程）；同步的 Sentry Start/WaitDone/Stop 和外层 adb 没有单独的硬期限，因此不保证整次工具调用在 60 秒内返回。这是**诊断**配置，不是 gVisor baseline 的上游超时。本工具不安装 APK，也不是 APK 接入、完整 baseline 或性能验收的替代。

rootfs 先打成标准 tar 归档，再传输并在设备解包，保留原符号链接及文件权限；不会把链接替换成普通文件。报告保留实际输入归档及其 SHA-256，打包、传输和解包的 stdout/stderr 分别进入 `rootfs-pack.log`、`rootfs-push.log`、`rootfs-unpack.log`，传输阶段失败时也可直接查看。

Go 主进程直接调用现有 `roles/sentry.Boot/Start/WaitDone/Stop`，内部使用 `host.New`、`systrap.NewHosted`、标准 `MapFile`/Context 和 `Kernel.CreateProcess`。appfs 在同一 Sentry 进程内固定 rootfs 与 bind 源并直接完成 VFS 挂载，不再创建 Gofer 子进程或 LISAFS 连接。每次请求地址空间时才创建独立 Rust peer，不预拉进程。测试进程间仅保留既定 Executor Bootstrap/三 FD、Ready、Create/Start 的适配；共享 syscall、queue、Context、D-Bus 和终止 pipe 保持原样。Detach 等待原 Rust child 的实际进程死亡。

单独构建 Go 驱动：

```bash
python3 shim/tools/hosted-tests/build.py tests/build/reports/shim-hosted-build
```

构建直接复用 `core/go.mod`，不需要 overlay、单独的 Go module 或生产源码改动。standalone 使用既有 `go:embed` 资源后端，保留框架正常装配；没有 APK assets 副本目录入口。工具既可验收 shim 的 A64 路径，也可用验证 rootfs 中的独立 `/rosetta` 启动新 xta64；普通 x86_64 ELF 若直接经既有 binfmt 启动仍选择原版 Box64，不能作为 shim 自带 x64 前端的验证。

报告目录保存实际二进制哈希、构建命令、设备属性、原执行参数、guest stdout/stderr、完整诊断日志和退出状态。Go 构建同时记录 HEAD 与实际 `core.patch`，绑定实际编译的接缝修改。Go mobile 初始化可能重定向原 stderr，因此驱动显式恢复到 `hosted.log`；Rust peer 的测试 logger 同样写 stderr，保留具体 DecodeError、guest PC 和真实进程退出信息。解码或执行失败不会用另一个程序、解释器或缩减输入代替。

`result.json` 的 `start_ms` 包含普通角色、文件系统、内核与初始 ELF 装配；`wait_ms` 是 `Start` 返回后等待 guest init 退出的时间；`shutdown_ms` 是 `WaitDone/Stop` 的调用成本；`total_ms` 还包括子进程回收等收尾。这些字段是工具内的阶段时间，不能把 `wait_ms` 当成全部生成代码的执行时间。当前普通程序的原生对照见[分层成本](../../../docs/results/shim.md)。
