# 普通 A64 程序的 Hosted 设备诊断

本工具把**Go Sentry/decorfs**与新的 Rust `Executor` 接起来，走现有 rootfs、VFS、普通文件、`execve`/ELF 装载和完整 gVisor task 路径。输入是调用者准备好的 rootfs 与命令；更换程序、参数和目录不修改框架，也不给 Rust 传 guest 代码或程序专用参数。

```bash
bazel run --config=local //tools/device -- hosted -serial SERIAL -mask 80 -rootfs /absolute/path/to/a64-rootfs -- /bin/busybox true
```

`-checkpoint 1500ms` 在 `Start` 后等待给定时长，把内核保存到设备目录 `checkpoint/`（容器随后以 0 退出），再用新的驱动进程从镜像恢复并等待 guest 结束。两阶段的输出分别保存为 `guest.stdout` 与 `restore-guest.stdout`，各阶段退出码见 `adb.log` 与 `restore-adb.log` 末尾的 `exit=`。guest 的文件偏移随内核保存，恢复后从原偏移写入新文件，所以 `restore-guest.stdout` 开头是与第一阶段输出等长的零字节空洞；同一机制经 APK 的入口见 [checkpoint 与 restore](../../../docs/subsystems/kernel/checkpoint.md)。

## 前置条件与常用参数

运行需要设备可执行的 A64 Android Rust peer、Go/NDK 工具链，以及 rootfs 中真实存在的 A64 ELF；rootfs 解释器与依赖库由调用者自备，工具不静默补装或替换。

| 参数 | 作用与约束 |
|---|---|
| `-mask <十六进制>` | 设备 CPU 亲和性掩码（如 `80`），可省略 |
| `-env NAME=VALUE` | 在 `--` 前重复传入以构造 guest 进程环境，不替换程序参数 |
| `-remote-dir <路径>` | 如 `/data/local/tmp/rosetta-hosted.NAME`，保留设备端 Sentry 数据，由调用者最终回收 |
| `-timeout <时长>` | 在 `--` 前传入 Go 时长（默认 `60s`，如 `10m`），控制 child 取消与 guest 等待；同步的 Sentry Start/WaitDone/Stop 与外层 adb 无单独硬期限 |
| `-checkpoint <时长>` | 在 `Start` 后等待指定时长保存内核镜像并重启驱动恢复执行 |
| `-cpuprofile <路径>` | 直接在设备上调用 `hosted-probe -cpuprofile PATH` 采样 Sentry 自身 Go CPU（供 `go tool pprof` 读取） |

> 诊断边界：独立 peer 仅使用进程内 Artifact 缓存，跨进程持久缓存请走 [APK 验证](../../../docs/testing/overview.md#dbt-缓存)。本工具的超时与配置仅用于**诊断**，不安装 APK，也不替代 APK 接入、gVisor baseline 或性能验收。

rootfs 先打成标准 tar 归档，再传输并在设备解包，保留原符号链接及文件权限；不会把链接替换成普通文件。归档的属主写成设备上解包的用户：toybox tar 总按归档恢复属主，普通用户无权 chown 成其他用户。运行结束删除归档和驱动二进制副本。

Go 主进程直接调用现有 `roles/sentry.BootWithTransport` 及 `StartAsync/WaitDoneAsync/StopAsync`，内部使用 `host.NewWithTransport`、`systrap.NewHosted`、标准 `MapFile`/Context 和 `Kernel.CreateProcess`。decorfs 在同一 Sentry 进程内固定 rootfs 与 bind 源并直接完成 VFS 挂载，不再创建 Gofer 子进程或 LISAFS 连接。每次请求地址空间时才创建独立 Rust peer，不预拉进程。脱离 Android Zygote 运行时，测试进程间通过 `SOCK_SEQPACKET` 替代 `IExecutor` NDK Binder（承载 Bootstrap/Ready、`attach` 回复随 `SCM_RIGHTS` 移交 `/proc/self/{fd,limits}`、Create/Start、FilesUpdated 与 SetProcessName）；共享 syscall、queue、Context 和终止 pipe 保持原样。Detach 等待原 Rust child 的实际进程死亡。

Go 驱动由 `cmd/` 下的源码直接复用 `runtime/core/sentry/go.mod`（经 Bazel `//tests/shim-device/hosted-tests:hosted_probe`）构建，不需要 overlay、单独的 Go module 或生产源码改动。standalone 使用既有 `go:embed` 资源后端，保留框架正常装配；没有 APK assets 副本目录入口。普通 x86_64 ELF 经现有 binfmt 规则进入 `/mnt/asl/opt/xta64/boot`，由 Box64 兼容层装载，所有 x64 执行交给 shim；它与 APK 使用同源资源，但不能替代 APK assets API 验证。

报告目录保存 peer 与驱动的 SHA-256（`binaries.sha256`）、设备属性、guest stdout/stderr、完整诊断日志（`hosted.log`、`adb.log`）和 `result.json`。Go mobile 初始化可能重定向原 stderr，因此驱动显式恢复到 `hosted.log`；Rust peer 的测试 logger 同样写 stderr，保留具体 DecodeError、guest PC 和真实进程退出信息。解码或执行失败不会用另一个程序、解释器或缩减输入代替。

`result.json` 的 `start_ms` 包含普通角色、文件系统、内核与初始 ELF 装配；`wait_ms` 是 `Start` 返回后等待 guest init 退出的时间；`shutdown_ms` 是 `WaitDone/Stop` 的调用成本；`total_ms` 还包括子进程回收等收尾。这些字段是工具内的阶段时间，不能把 `wait_ms` 当成全部生成代码的执行时间。当前普通程序的原生对照见[分层成本](../../../docs/results/shim.md)。
