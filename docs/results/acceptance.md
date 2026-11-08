# 验收结果

[文档目录](../README.md) · [验收契约](../development/validation.md) · [Box64 官方测试](../development/x64-validation.md) · [术语表](../guide/glossary.md)

本页记录当前产物的验收结果。要验证什么、怎样判定见[验收契约](../development/validation.md)；性能见[分层成本](shim.md)。

```mermaid
flowchart LR
    A["冻结源码、APK 与输入"] --> B["ARM64 baseline"]
    A --> X["Box64 官方测试"]
    A --> T["相关设备与框架测试"]
    B --> R["保留失败、回退与未覆盖项"]
    X --> R
    T --> R
```

baseline 是固定输入下的完整回归；target 是测试目标，shard 是上游声明的分片，GTest body 是具体测试子项。历史通过集合用于查回退，不把历史单跑成绩计入当前通过数。

## 一览

| 验收项 | 结果 | 产物与条件 |
|---|---|---|
| ARM64 baseline（gVisor 原版 256 个目标） | 252/256，零回退 | API36.1 ARM64 模拟器、debug APK `47ee6745…`、源码 `79099d3` |
| Box64 官方测试（产品） | 34/34 | 真机 951bc1ce0622、同一 debug APK |
| Box64 官方测试（Hosted） | 34/34 | 真机 951bc1ce0622 CPU7、源码 `79099d3` |
| shim 设备库测试 | 820 通过、0 失败、39 项按条件忽略 | 真机 CPU7、源码 `79099d3` |
| `/dev/shim` 端到端 | 通过 | 真机、源码 `79099d3`；普通 A64 客户端经 Go Sentry 与 Hosted 执行端 |
| appfs Go 设备测试 | 52/52 | 真机、源码 `79099d3`；含共享属性、私有目录隐藏、跨进程提交可见性、真实 SIGKILL 与恢复 |
| ExecutorPressure | 7/7 | API36.1 ARM64 模拟器、同一 debug APK 与测试 APK |

## ARM64 baseline

条件：API36.1 ARM64 模拟器（8 CPU、4 KiB 页）、debug APK `47ee6745…`（dexopt speed）、源码 `79099d3`、gVisor `release-20261005.0` 的原版 256 个目标、Jobs2、上游声明的分片与时限（[上游测试接入](../development/upstream-tests.md)）。APK 完整 SHA-256 为 `47ee67450d187b2c11dc574ffbc8997d6cea511e36e01b8c70b99e31562f3e84`。

| 项目 | 结果 |
|---|---|
| 目标 | 256 个中 252 通过：有上游声明的 251 个通过 247 个，无声明的 5 个补充诊断全部通过 |
| 回退 | 历史 231、240、250、252 项通过集合逐项零回退；与参考轮逐 target、shard、GTest body 比较，三层零回退（target 252、shard 458、body 13765） |
| 失败 | host_pty、iouring、mmap、socket_netlink_netfilter，均为[已知限制](../architecture/overview.md#已知限制) |
| sigstop_test | 通过，269.8 s / 上游 300 s 预算；第四项（100 线程 × 10 次 fork）占大部分时间，在模拟器 debug APK 下仍贴近时限 |

## Box64 官方测试

固定提交的原版 Box64 CTest 清单 34 项，保留原测试件、参数、各项环境变量（FASTNAN、FASTROUND、AVX 等）、参考输出与判定规则，每项独立容器串行执行（[运行方法](../development/x64-validation.md#运行)）。

| 路径 | 结果 | 条件 |
|---|---|---|
| 产品 | 34/34，全部 exit 0 且 stdout 与参考逐字节一致 | 真机 951bc1ce0622（Android 14），debug APK `47ee6745…`；Mac runsc → Provider → Supervisor → Worker，xta64 资源经 APK assets 装入 |
| Hosted | 34/34，判定同上 | 真机 951bc1ce0622 CPU7，独立 Hosted 驱动与执行器、源码 `79099d3`；与产品 APK 分开记录 |

覆盖动态装载、A64 glibc wrapping、C++ 线程、fork、contexts、longjmp 与信号、x87、SSE/SSE4.2、AVX、AES、SHA、XSAVE 与 MMX。测试 rootfs 不含 x64 动态链接器或 x64 glibc；`x64lib` 是 Box64 上游自带的未 wrap 模拟库。

## 设备与框架测试

| 测试 | 结果 | 条件 |
|---|---|---|
| shim 设备库测试 | 820 通过、0 失败、39 项按条件忽略 | `shim/tools/device-tests.sh … --no-emission`，真机 CPU7；含 YMM、XSAVE、BRK 逐词恢复、持久缓存、执行映像入口与直接调用、全部指令族运行时测试。原生分派另做 emission 专项（`runtime::tests::native`），20 项通过、1 项条件忽略，包含跨块标志恢复与执行映像切换，发射字节全部可由 LLVM 解码；默认完整回归不捕获发射物 |
| appfs Go 设备测试 | 50/50 | 本进程与跨进程提交、旧 FD 的链接计数和宿主大小、已缓存空操作表时的真实 SIGKILL 恢复；SQL 错误和并发冷启动 |
| `/dev/shim` 端到端 | 通过 | `shim/tools/execution-device-tests.sh`：ioctl 校验、enter、直接调用中的系统调用与嵌套回调、fork 继承、关闭 FD 后的映射生命期、复制到普通内存的入口字节失效 |
| xta64 浮点转换 | 通过 | `shim/xta64/tools/test-floating.sh`：按 loader 的 glibc 编译条件核对 x87/MMX 的编码、舍入、80 位缓存与 MMX |
| ExecutorPressure | 7/7（约 21 s） | 同一 debug APK；失败 exec 重试、失败 init 回收、共享宿主 inode、idle 复用与替换、组件压力、持久缓存生命周期 |

## x64 gVisor 诊断

保留[主动诊断入口](../development/upstream-tests.md#x86_64-诊断)，但当前产物没有重跑。它不纳入 x64 默认验收，也不用于替代 Box64 官方测试。

## 覆盖缺口

| 缺口 | 说明 |
|---|---|
| 普通软件全集 | 验收集合之外的完整程序与 Linux 生命周期 |
| x64 信号现场 | 静态 `signal-ymm` 探针在 shim 与原版 Box64 解释器下都以 139 退出，没有通过的 YMM 信号现场探针 |
| clone3 | Box64 对 x64 `clone3`（435）返回 ENOSYS |
| 持久缓存 | 多块 bundle 与普通绝对内存地址的重定位未实现 |
| API26 | 当前 shim 的 baseline 只在 API36.1 验收；本页没有当前产物的 API26 完整结果 |
