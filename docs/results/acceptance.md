# 验收结果

[文档目录](../README.md) · [验收契约](../development/validation.md) · [Box64 官方测试](../development/x64-validation.md)

本页记录当前产物的验收结果。要验证什么、怎样判定见[验收契约](../development/validation.md)；性能见[分层成本](shim.md)。

## 一览

| 验收项 | 结果 | 产物与条件 |
|---|---|---|
| ARM64 baseline（gVisor 原版 256 个目标） | 252/256，零回退 | API36.1 ARM64 模拟器、debug APK `78f8c5b5…`、源码 `c7ec5b6` |
| Box64 官方测试（产品） | 34/34 | 真机 951bc1ce0622、同一 debug APK |
| Box64 官方测试（Hosted） | 当前缓存产物未验证 | 既有 34/34：真机、release 独立执行器、源码 `597d6e4` |
| shim 设备库测试 | 820 通过、0 失败、39 项按条件忽略 | 真机 CPU7、源码 `c7ec5b6` |
| appfs Go 设备测试 | 50/50 | 真机、源码 `c7ec5b6`；含共享属性、真实 SIGKILL 与恢复 |
| ExecutorPressure | 7/7 | API36.1 ARM64 模拟器、同一 debug APK 与测试 APK |
| x64 gVisor 诊断（不计入验收） | 190/256 | API36.1 ARM64 模拟器、debug APK、源码 `ff07646` |

## ARM64 baseline

条件：API36.1 ARM64 模拟器（8 CPU、4 KiB 页）、debug APK `78f8c5b5…`（dexopt speed）、源码 `c7ec5b6`、gVisor `release-20261005.0` 的原版 256 个目标、Jobs2、上游声明的分片与时限（[上游测试接入](../development/upstream-tests.md)）。APK 完整 SHA-256 为 `78f8c5b51b454bd70cf802c583559ef7591895c7709f907798579a1fee8165e0`。

| 项目 | 结果 |
|---|---|
| 目标 | 256 个中 252 通过：有上游声明的 251 个通过 247 个，无声明的 5 个补充诊断全部通过 |
| 回退 | 历史 231、240、250、252 项通过集合逐项零回退；与参考轮逐 target、shard、GTest body 比较，三层零回退（target 252、shard 458、body 13765） |
| 失败 | host_pty、iouring、mmap、socket_netlink_netfilter，均为[已知限制](../architecture/overview.md#已知限制) |
| sigstop_test | 通过，268.9 s / 上游 300 s 预算。第四项（100 线程 × 10 次 fork）约 212.6 s，在模拟器 debug APK 下仍贴近时限 |

## Box64 官方测试

固定提交的原版 Box64 CTest 清单 34 项，保留原测试件、参数、各项环境变量（FASTNAN、FASTROUND、AVX 等）、参考输出与判定规则，每项独立容器串行执行（[运行方法](../development/x64-validation.md#运行)）。

| 路径 | 结果 | 条件 |
|---|---|---|
| 产品 | 34/34，全部 exit 0 且 stdout 与参考逐字节一致 | 真机 951bc1ce0622（Android 14），debug APK `78f8c5b5…`；Mac runsc → Provider → Supervisor → Worker，xta64 资源经 APK assets 装入 |
| Hosted | 既有 34/34，同一判定；appfs 缓存版本未重跑此路径 | 同一真机，release 独立执行器与 Go Sentry/appfs，源码 `597d6e4` |

覆盖动态装载、A64 glibc wrapping、C++ 线程、fork、contexts、longjmp 与信号、x87、SSE/SSE4.2、AVX、AES、SHA、XSAVE 与 MMX。测试 rootfs 不含 x64 动态链接器或 x64 glibc；`x64lib` 是 Box64 上游自带的未 wrap 模拟库。

## 设备与框架测试

| 测试 | 结果 | 条件 |
|---|---|---|
| shim 设备库测试 | 820 通过、0 失败、39 项按条件忽略 | `shim/tools/device-tests.sh … --no-emission`，真机 CPU7；含 YMM、XSAVE、BRK 逐词恢复、持久缓存、gate 与 bridge、全部指令族运行时测试。原生分派另做 emission 专项，17 项通过、1 项条件忽略，包含新增跨块标志恢复；默认完整回归不捕获发射物 |
| appfs Go 设备测试 | 50/50 | 本进程与跨进程提交、旧 FD 的链接计数和宿主大小、已缓存空操作表时的真实 SIGKILL 恢复；SQL 错误和并发冷启动 |
| ExecutorPressure | 7/7（约 21 s） | 同一 debug APK；失败 exec 重试、失败 init 回收、共享宿主 inode、idle 复用与替换、组件压力、持久缓存生命周期 |

以下框架定点验证覆盖 Worker、Binder 与 runsc 接入，与执行端实现无关，记录于所注提交；之后的 baseline 与 ExecutorPressure 覆盖其主路径。

| 验证 | 条件 | 结果 |
|---|---|---|
| stub 复用与生命周期 | 真机、API26、API36；提交 `3759551` | 各 5 项，共 15 项通过；六个空闲实例保留，三轮复用全部原 Worker ID 与 Binder |
| 组件压力 | 同上 | 测试数据库占满 512 个组件预留（不启动 512 个进程）；回收六个 idle 后可创建另一容器，原 active 继续运行与暂停/恢复 |
| executor 最终退役 | API26/API36 模拟器与真机；提交 `3ff56cc` | Go 定点每设备 700 个顶层测试，共 2,100 次；Android 定点 22 项（真实 Binder 重要绑定、原实例死亡、池满/压力退役、失败引导、空闲复用、管理停止后继续执行） |
| Mac runsc 接入 | API26/API36 模拟器；提交 `4ffce98` | 冷启动、暖 Binder 复用、并发 CLI、exec/信号、Supervisor 进程死亡后的管理恢复；空输入、17 字节、1 MiB 二进制逐字节一致，stdout/stderr 分离，Exit=37；8 MiB 输入背压时可取消；共享绑定、断连、死绑定重绑、迟到回调、拒绝与空 Binder；一次启动 ACK 丢失后业务 Start 只发送一次；连续 20 次 CLI 后 FD 数与 reverse 无增长 |

API26 没有 SDK 的 `onNullBinding` 回调，该错误路径直接调用产品自身 override 验证。

## x64 gVisor 诊断

这是[主动诊断](../development/upstream-tests.md#x86_64-诊断)，不纳入验收门槛，也不以它判定 Box64 官方测试。

条件：API36.1 ARM64 模拟器、debug APK、源码 `ff07646`、原版 256 个目标、Jobs2、上游时限。256 个目标通过 190 个，失败 66 个（57 个 rc=1，9 个超时）。

| 失败类别 | 说明 |
|---|---|
| 与 A64 相同 | host_pty、iouring、mmap、socket_netlink_netfilter，属于[已知限制](../architecture/overview.md#已知限制) |
| 超时 | cgroup2、fork、fcntl、mmap、mount、pidfd、prctl_setuid、proc、ptrace；以 fork 密集与大量子项为主 |
| x64 特有 | 按更早三轮的日志归属，多数是 Box64 兼容层的长尾（syscall 表、open 标志换算、未 wrap 符号、ELF 装载器），约 10 项是 shim 的 x64 信号与现场问题；这一轮没有逐项重新归属 |

## 覆盖缺口

| 缺口 | 说明 |
|---|---|
| 普通软件全集 | 验收集合之外的完整程序与 Linux 生命周期 |
| x64 信号现场 | 静态 `signal-ymm` 探针在 shim 与原版 Box64 解释器下都以 139 退出，没有通过的 YMM 信号现场探针 |
| clone3 | Box64 对 x64 `clone3`（435）返回 ENOSYS |
| 持久缓存 | 多块 bundle 与普通绝对内存地址的重定位未实现 |
| API26 | 当前 shim 的 baseline 只在 API36.1 验收；API26 只有上表的框架定点 |
