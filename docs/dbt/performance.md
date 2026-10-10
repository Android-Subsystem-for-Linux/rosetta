# DBT 性能

[文档目录](../README.md) · [执行模型](execution.md) · [块翻译](translation.md)

目标是让 guest 的热代码接近原生速度。计算与规整访存已基本做到;剩下的差距集中在调用/返回、间接跳转、冷翻译和进程出生。

## 当前数字

真机 Redmi 22101317C(Snapdragon 4 Gen 1,Android 14),同一个 a64bench ELF 交替在原生与容器内运行,热态取第 2–4 轮中位数:

| 核 | 原生 ns/次 | 容器 ns/次 | 倍数 |
|---|---:|---:|---:|
| cpu_int | 2.51 | 2.51 | 1.00× |
| sp_dense | 5.01 | 5.03 | 1.00× |
| rmw_run / rmw_adds / rmw_regoffset | 1.23–1.35 | 1.27–1.36 | 0.98–1.08× |
| simd_regoffset | 2.52 | 2.58 | 1.02× |
| ibranch_poly4 | 2.88 | 3.52 | 1.22× |
| call_tree(fib 递归) | 1.33 | 3.51 | 2.65× |
| call_chain(8 层调用链) | 7.52 | 21.57 | 2.87× |
| callret(空函数调用) | 1.01 | 3.02 | 3.00× |
| ibranch_mono | 0.75 | 2.18 | 2.90× |
| cold_blocks 首轮(每块) | — | 13.4 µs | — |

系统维度(a64bench 默认套件,同一台设备,debug APK):

| 项目 | 原生 | 容器 |
|---|---:|---:|
| getpid 往返 | 0.13 µs | 2.8 µs |
| 256 MiB 首次触页 ×3 | 0.34 s | 1.4–1.7 s |
| fork,命中空闲 stub(p50) | 4.4 ms | 7.6–8.6 ms |
| fork,需要新 Worker 出生 | — | debug 包约 720 ms,release 包约 335 ms |

callret、ibranch_mono 这类核每次迭代只有一两条有效指令,倍数反映的是出口的固定开销;真实程序里调用之间夹着更多工作,差距会被摊薄。

## 已完成的优化

| 优化 | 效果 |
|---|---|
| 基址钉住、硬件寻址吸收偏移、SP 直接映射 | 计算与规整访存 ≈1.0× |
| 调用/返回配对(宿主 `bl`/`ret` + 分支缓存返回表) | call_chain 11.5× → 2.9×,call_tree 3.5× → 2.7× |
| 间接跳转目标表(256 项直接映射,取代每线程 4 项提示) | ibranch_mono 3.9× → 2.9× |
| 延迟直连(目标发布后 `nop`→`b`) | 目标晚于前驱发布时,热链不再经过跳转表 |
| 自循环展开、回边复用基址 | 循环内地址计算移出回边 |

## 剩余差距

| 位置 | 原因 | 可能的方向 |
|---|---|---|
| 调用/返回 | 每次调用要写返回槽并经过调用桩;返回要查表比较 | 把返回槽写入与调用桩合并;热返回的比较序列再缩短 |
| 单目标间接跳转 | 每次都查目标表 | 出口内联一个最近目标的比较 |
| 块入口轮询 | 每个块入口一次 `ldr` + `cbz` | 对已经直连的热链进一步省略中间轮询(受 1024 条指令上限约束) |
| 冷翻译 | 每块约 13 µs | 缩短解码与重命名路径;缓存命中率 |
| Worker 出生 | 新地址空间需要一个 AMS 进程 | 进程内初始化(ART、Go/Rust 运行时、线程)的成本 |

## 慢测试的归因

上游 baseline 里耗时最长的目标大多不是被 DBT 热代码拖慢:

| 目标 | 耗时 | 主要成本 |
|---|---:|---|
| socket_inet_loopback_isolated | 520–560 s | 166 个子项各开一个容器(每个约 1.2 s);TCP TIME_WAIT/FIN_WAIT2 等计时器等待约 350 s |
| socket_unix_dgram_local | 约 420 s | FragmentedSendMsg/RecvMsg 每项上千次 mmap 与首次触页 |
| sigstop | 约 350 s | SIGCONTAbortsSIGSTOP:100 个线程并发 fork 共 1000 次,几乎每次都要出生新 Worker |
| socket_unix_pair | 约 325 s | SendCredsRacesWithPeerReap:5000 次 fork + 回收 |
| proc | 约 205 s | VerifyTaskChildrenNeverReportsZeroTID:2048 次 fork |

baseline 使用 debug APK。debuggable 应用的 ART 不使用 AOT 代码,每个 Worker 出生要多花一倍时间,所以 fork 与启动密集的目标在 release 包上会明显更快。

## 测量方法

- 原生与容器运行同一个 ELF、同一组参数,轮次交替,记录 APK、ELF、runsc 的 SHA-256 与设备信息:`tests/bench/a64bench/run_device.py`。
- 每个核跑四轮,首轮单列,热态取后三轮中位数;核的校验值必须一致,`compare_dbt.py` 拒绝不完整或不一致的记录。
- 模拟器只用于正确性,不能证明真机 cycles。
- 静态指令数减少不等于耗时同比减少,每项优化都要在真机上做同输入 A/B。

工具用法见 [a64bench](../../tests/bench/a64bench/README.md)。
