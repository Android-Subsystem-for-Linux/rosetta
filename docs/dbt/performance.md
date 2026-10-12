# DBT 性能

[文档目录](../README.md) · [执行模型](execution.md) · [块翻译](translation.md) · [QEMU TCG 参考](qemu-tcg.md)

目标是让 guest 的热代码接近原生速度。历史真机微基准显示计算与规整访存可以接近原生;需要继续分析调用/返回、间接跳转与冷翻译。进程出生另行测量,不把它归入指令翻译成本。

## 历史真机对照

真机 Redmi 22101317C(Snapdragon 4 Gen 1,Android 14),同一个 a64bench ELF 交替在原生与容器内运行,热态取第 2–4 轮中位数。以下记录属于固定的 debug APK,已核对归档 APK 的 debuggable 标志,不代表当前构建:

| 输入 | SHA-256 |
|---|---|
| APK | `fc16713d013f076d17d8587733a2b85e749db6c833fb1bc2ebfba9d15b02be4d` |
| a64bench ELF | `b0d3940abc9a10bb1d55ddd6f0d1a2c922fe1b235afb3215690ee8c319ff074f` |
| runsc | `966497f24d926df1571681cb27250ed105db13b23de96c3425b309cfc5a07072` |

参数为 `dbt 10000000 4096`,两组交替记录各含四轮,下面列第一组的热态中位数:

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
| cold_blocks 首轮执行/翻译/发布合计(每块) | — | 13.4 µs | — |

系统维度(a64bench 默认套件,同一台设备,debug APK):

| 项目 | 原生 | 容器 |
|---|---:|---:|
| getpid 往返 | 0.13 µs | 2.8 µs |
| 256 MiB 首次触页 ×3 | 0.34 s | 1.4–1.7 s |
| fork,命中空闲 stub(p50) | 4.4 ms | 7.6–8.6 ms |
| fork,需要新 Worker 出生 | — | debug 包约 720 ms,release 包约 335 ms |

callret、ibranch_mono 这类核每次迭代只有一两条有效指令,倍数反映的是出口的固定开销;真实程序里调用之间夹着更多工作,差距会被摊薄。

另一个固定 debug APK `575274a9284559aa21c55962dea723ef7aa83d2991c32fd98fb3af95c5fc4eb0` 的两组记录中,callret 为 3.00–3.01 倍、call_chain 为 2.82–2.83 倍、call_tree 为 2.34–2.47 倍。其 ELF 为 `6a2342d6a207b1ed9a6c85af52e1c232aadf9561b0ede54cb964d57ba6812988`,与上表不同,因此不能将两张表直接作为代码改动的 A/B 收益。两组产物均已逐项核对轮次、迭代数与原生/容器 checksum。

这些测量证明特定热核可以接近原生,不能转记给新 APK,也不是 QEMU 与 a64shim 的性能对比。当前代码的静态成本与可实施候选见 [QEMU TCG 参考](qemu-tcg.md#已确认的成本与证据边界)。

## 已完成的优化

| 优化 | 效果 |
|---|---|
| 基址钉住、硬件寻址吸收偏移、SP 直接映射 | 计算与规整访存 ≈1.0× |
| 调用/返回配对(宿主 `bl`/`ret` + 分支缓存返回表) | call_chain 11.5× → 2.9×,call_tree 3.5× → 2.7× |
| 间接跳转目标表(256 项直接映射,取代每线程 4 项提示) | ibranch_mono 3.9× → 2.9× |
| 延迟直连(目标发布后 `nop`→`b`) | 目标晚于前驱发布时,热链不再经过跳转表 |
| 自循环展开、回边复用基址 | 循环内地址计算移出回边 |
| 冷块按需解码与区域结果复用 | 普通 n 条指令只解码 n 次；扩取/缩短复用仍相同的前缀 |
| 返回槽的已知对齐发射 | 调用点取槽由三条缩为 ADD/BFI 两条，缓存换址语义保持原样 |

解码次数和指令数的变化是静态指标，尚无对应的新产物真机 A/B 耗时，不能折算为百分比加速。动态 BR/RET 的目标表查询保持不变。

## 剩余差距

| 位置 | 原因 | 可能的方向 |
|---|---|---|
| 调用/返回 | 每次调用要写返回槽并经过调用桩;返回要查表比较 | 把返回槽写入与调用桩合并;热返回的比较序列再缩短 |
| 单目标间接跳转 | 每次都查目标表 | 出口内联一个最近目标的比较 |
| 块入口轮询 | 每个块入口一次 `ldr` + `cbz` | 对已经直连的热链进一步省略中间轮询(受 1024 条指令上限约束) |
| 冷翻译 | 历史 cold_blocks 首轮执行/翻译/发布合计约 13 µs/块 | 单次解码已复用；继续分离测量分析、重命名、发射与发布 |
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

下列 debug 产物与输入已固定，用于解码复用与调用取槽优化的真机 A/B。尚无两者在同一 Android 真机上的新耗时对照；模拟器 baseline 的 252/256 只证明正确性验收，不作为加速结论。

| A/B 固定输入 | SHA-256 / 参数 |
|---|---|
| 优化前 debug APK | `8a7ef7b970704c9d04373e52c0b8827e89f3121474361befba1e818710ffd3db` |
| 优化后 debug APK | `8d85968764e222ccd9c4447dde751f2cb13b406c7c97bb2785d968bc76d4802f` |
| 同一 a64bench ELF | `6a2342d6a207b1ed9a6c85af52e1c232aadf9561b0ede54cb964d57ba6812988` |
| 同一 runsc | `fb2b07b9739e068de2d706058cbd15e7e158c62484906df5a048808eef6bdd32` |
| 两侧参数 | `dbt 10000000 4096` |

- 原生与容器运行同一个 ELF、同一组参数,轮次交替,记录 APK、ELF、runsc 的 SHA-256 与设备信息:`tests/bench/a64bench/run_device.py`。
- 每个核跑四轮,首轮单列,热态取后三轮中位数;核的校验值必须一致,`compare_dbt.py` 拒绝不完整或不一致的记录。
- 模拟器只用于正确性,不能证明真机 cycles。
- 静态指令数减少不等于耗时同比减少,每项优化都要在真机上做同输入 A/B。

工具用法见 [a64bench](../../tests/bench/a64bench/README.md)。
