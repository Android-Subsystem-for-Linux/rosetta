# 原 Go syscallThread 与 Rust 服务互通

这里的测试驱动直接调用当前 `core/pkg/sentry/platform/systrap` 中的 `syscallThread.syscall`，包括它实际使用的 hosted `waitSyscall`；不复制消息布局或 futex 等待实现。Go build overlay 只在显式构建时向该包加入测试入口，不修改仓库中的 core 文件，也不改变产品构建链。

```sh
python3 shim/tools/syscall-tests/build.py tests/build/reports/shim-syscall-peer
```

输出为 Android ARM64 `syscall-probe`，使用产品的 CGO=1、`rosetta_mobile_assets`，NDK 版本从仓库 `gradle.properties` 读取。运行方式为 `syscall-probe [-timeout=30s] /path/to/syscall_peer`。构建命令、源文件指纹和二进制指纹保存到报告目录；此脚本只构建，不操作设备。

Rust 测试 peer 必须满足以下测试契约：

- 继承的 FD 3 是 16KiB memfd；前两页是原 syscall 消息，Go 侧以原 `initRequestReplyAddresses` 初始化。Rust 侧请求页只读、回复页可读写。
- 逻辑容量为 65536；stub 范围为 `1<<47 .. (1<<47)+8192`，消息位于 stub 起点、文件偏移为 0。资源表的原 FD 编号为 10、descriptor 为 1；测试数据在同一 memfd 的偏移 8192。
- 真实服务可接受请求后，stdout 第一行输出 `READY`。stdin EOF 请求本地停止并 join；不能通过伪造 syscall 成功回复来停止。
- 停止时保留逻辑地址 `0x4000` 的共享页，读取并核验 4096 字节的 `byte(index*37+11)` 模式，再把前 8 字节写为 `SHIMSYNC`。Go 等到 peer 退出后从原 memfd 核验全部 4096 字节，验证双向共享数据。

驱动逐次输出真实请求参数、结果和 errno，覆盖匿名/文件共享映射、权限变更、部分解除映射、空洞、无效原 FD、未实现 syscall，以及同机原生 `membarrier` query 的结果对照。默认 30 秒限制整个会话；超时终止测试子进程，确认进程退出后才调用既有 `markDead` 取消 Sentry 等待。这只是独立互通验证，不代表完整 Hosted 产品、普通程序或性能验收。
