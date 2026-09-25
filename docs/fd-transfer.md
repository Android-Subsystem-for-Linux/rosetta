# 文件描述符传递

## 两种用法，同一底层边界

Go 的 FD 传递层统一负责抽象 UDS、`SO_PEERCRED` 同 UID 验证、`SCM_RIGHTS` 编解码、消息长度检查和异常时关闭已接收的 FD。Rust 侧的接收结构由系统头经 bindgen 生成，并由 `a64shim` 接管原生 FD 的使用和关闭。控制 RPC 与 systrap 文件映射使用不同会合方式，但共享这些传递和身份检查规则。

地址空间会合时，sentry 将三个 memfd 和有序 FD socket 一次性交给具体 worker。Rust 启动前再次用 NDK 生成的 `SO_PEERCRED` 绑定核验该 socket 的对端 UID；传入的四个 FD 保持调用方所有权，Rust 仅复制 socket 并持有共享映射。其后每次 `MapFile` 只传一个映射 FD。

**控制 RPC：**需要附带 FD 时，客户端生成至少 128 位随机 cookie，把它写入该次 Kratos 请求的 metadata，并向目标实例的 FD 侧通道发送 `cookie + SCM_RIGHTS`。服务端先验证 UID 和帧，再将 FD 放入有界会合表，回写接收 ACK。客户端确认 ACK 后才移交本次调用持有的 FD；发送失败或 ACK 不明确时保留原件，以新 cookie 重试。中间件按 cookie 等待会合；handler 显式领取后取得所有权，未领取的 FD 在请求结束时关闭。取消、超时、重复 cookie、连接断开和服务关闭都主动关闭相应 FD；过期回收有独立定时器，不依赖下一条消息到来。没有 FD 的 RPC 不建立侧通道。

**systrap `MapFile`：**原版共享内存请求和回复保持不变。sentry 在每个已串行化的 syscall 通道上，按请求顺序发送映射 FD 的引用；worker 的 Rust 执行器依次接收本地 FD，完成 `mmap` 后关闭接收件。这里用请求顺序会合，无须为每次映射新增 gRPC 调用或 cookie。发送方在原版请求完成前保留源 FD；回复与关闭通道承担完成或失败信号。通道启动时双方验证 UID，断开时清理尚未消费的消息和 FD。

Android `AddressSpace.MapFile` 已把发送 FD 与原版 `syscallThread` 的 `mmap` 请求放进同一把锁，并在发送前核对 worker 回报的地址窗；`Unmap` 也走同一个请求页。原版请求页可在没有 ptrace `subprocess` 的 Service worker 模式下使用，正常的 systrap 子进程模式仍执行原有存活检查。`Platform.NewAddressSpace` 与 `Context.Switch` 尚未接入该地址空间。

**LISAFS gofer：**根目录与每个 bind 源各有一条连接，每次 Kratos 控制 RPC 用 cookie 会合一个 socket FD。发送方只关闭本地描述符，不能在已捐出的 socket 上调用会触发 `shutdown` 的包装对象 `Close`；否则 `SCM_RIGHTS` 副本也会断开。gofer 收到全部连接后开始服务，源路径与文件/目录类型随 RPC 核验。

控制面 ACK 表示“接收端已持有 FD 引用”，不表示 handler 已成功使用。RPC 的业务应答仍决定业务结果。所有 FD 都采用明确的“借用、移交、领取、关闭”状态，不把原始整数藏在可被下行 RPC 继承的 context 中。

## 验收

当前已在 Android arm64 模拟器验证两段链路。原生探针从三个 memfd 建立 systrap 队列、现场和 syscall 请求页，经有序 `SCM_RIGHTS` 传入可执行映射 FD，连续执行 `mmap`、`munmap` 与三次客体 `svc`。另把 Go 编成 `c-shared`，由 ART `app_process` 加载，实际走通 Kratos RPC、metadata cookie、接收 ACK、四个 FD 的侧通道会合和 Rust 执行端装配；重复装配被拒绝。普通 `go test` 可执行文件占用了候选实时信号，不能代替 `libgojni.so` 测试该入口。

同一 `c-shared` 探针随后装入临时 Android FGS APK。在应用 UID 和 SELinux 域下，Kratos/FD 装配通过；AMS 的 Service 记录显示 `isForeground=true`，`rosetta-guest-0` 与 `rosetta-syscall` 两条原生线程都属于该 Service PID。进一步的设备探针用原版 systrap syscall 请求页映射 guest 代码和栈，实际执行 arm64 `svc` 并从 `contextQueue` 收到原始 PC、x8 与虚拟 TLS。

还在**两个不同 FGS Service PID** 复验了同一链路：sentry Service 建立共享页，通过具体 worker 的 Kratos RPC 和 `SCM_RIGHTS` 将四个 FD 交给 executor Service；随后连续发送代码和只读数据两个映射 FD。guest 从第二张映射读到指定 64 位值，三次 `svc` 的现场均保留该值，最后通过原版请求页解除数据映射。AMS 同时记录两个 Service 为前台；`rosetta-guest-0` 和 `rosetta-syscall` 仅出现在 executor PID。Kotlin 真实 spawn 认领及容器生命周期仍未覆盖。

1. 真实跨进程传三个 stdio FD：先发侧通道或先发 RPC 都能会合；发送端在 ACK 前保持原件打开，ACK 后关闭原件不影响接收件。
2. handler 领取、拒绝领取、提前返回、取消、超时、重试、重复 cookie、服务关闭的路径均检查 FD 数回到基线；异 UID 和畸形控制消息被拒绝。
3. 连续两个 `MapFile` 请求在同一 systrap syscall 通道上收到对应顺序的 FD，并验证文件内容与映射权限：模拟器双 FGS Service 已覆盖。断线和映射失败的 FD 收口仍待验收。
