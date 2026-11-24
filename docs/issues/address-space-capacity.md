# guest 地址空间 256GiB 上限：大块可写预留失败

容器内进程只能看到 256GiB 地址空间，且执行端按 1:1 把它预先映射在宿主里。需要一次性拿到数 GB **连续**地址的进程因此失败，即使实际驻留内存只有 1.7GB、设备还剩数 GB 空闲。Node 是当前最容易命中的宿主：它在启动后把堆页撒满整个窗口，之后任何 WebAssembly 内存预留都拿不到连续区间。

## 现象

在容器里运行 dsh（Node 24 + WebAssembly）时，首个发往 `api.deepseek.com` 的请求失败：

```
[llm-deepseek-api-key] model listing from https://api.deepseek.com/models failed
  (LlmError: could not reach https://api.deepseek.com/models
   cause=WebAssembly.Instance(): Out of memory: Cannot allocate Wasm memory for new instance)
```

同一镜像在普通 Linux 容器里正常。失败与凭据、DNS、TCP、TLS、出网策略都无关：容器内 `/models` 返回 200，流式 `/chat/completions` 返回 200，连续 10 分钟探测无失败。

## 复现

不需要 dsh，任意 Node 进程在容器里加大堆之后都必然失败：

```js
const held = [];
for (let i = 0; i < 400000; i += 1) held.push({ i, text: "item-" + i + "-xxxxxxxxxxxxxxxxxxxx" });
for (const megabytes of [4096, 2048, 1024, 512]) {
  try {
    new WebAssembly.Memory({ initial: 1, maximum: megabytes * 16 });
    console.log(megabytes + "MB ok");
    break;
  } catch (error) {
    console.log(megabytes + "MB FAILED");
  }
}
```

| 环境 | 结果 |
|---|---|
| Linux 容器（colima，runc） | `4096MB ok` |
| 设备 guest（systrap/hosted） | 4096 / 2048 / 1024 / **512MB 全部 FAILED** |

## 根因

guest 的地址空间容量由执行端决定，不是内核探测出来的：

```
shim/src/runtime/hosted/attach.rs:10    const DEFAULT_CAPACITY: u64 = 256 << 30;
shim/src/runtime/hosted/attach.rs:26-30 capacity = bootstrap.minimum_capacity == 0 ? DEFAULT_CAPACITY : minimum_capacity
shim/src/runtime/memory/address_space.rs:115  guest: Some(Reservation::new(capacity)?)
shim/src/runtime/memory/reservation.rs:42-51  mmap(NULL, capacity + 2 页, PROT_NONE, MAP_NORESERVE)
shim/src/runtime/hosted/attach.rs:114-115     ready.capacity = capacity
core/pkg/sentry/platform/systrap/systrap.go:380-385
    func (p *Systrap) MaxUserAddress() hostarch.Addr {
        if p.stubHost != nil { return hostarch.Addr(p.stubHost.capacity()) }
        return hostarch.Addr(maxStubUserAddress)
    }
```

hosted 模式下 `MaxUserAddress()` 直接返回执行端容量，Sentry 用它建 mmap layout（`third_party/gvisor/pkg/sentry/mm/arch → NewMmapLayout`），于是 guest 的可用区间是 `[0x400000, 256GiB)`。

三处独立观测互相对齐：

| 观测点 | 数值 |
|---|---|
| 容器内 `/proc/self/maps` 地址上界 | `0x4000000000` = 256GiB |
| 设备上 executor 进程 VSZ | 263GB（256GiB 预留 + 自身） |
| 代码常量 | `256 << 30` |

## 为什么 256GiB 会不够

地址空间是编号范围，不是内存。V8 为每次 wasm 内存预留一大段 `PROT_NONE` 保护带，实际只提交几页：

| 项 | 数值 |
|---|---|
| 单个 `new WebAssembly.Memory` 预留的地址空间 | 8388544KB ≈ 8GB |
| 其中实际提交 | 64KB 量级 |
| dsh 进程整体映射 | 1.7GB（1249 个 VMA） |

所以“256GiB 远超设备内存”并不成立：**用 1.7GB 物理内存就能把 256GiB 编号空间用光**，因为占用的是编号。

关键在于**最大连续空洞**，不是总量。实测同一份进程在两边的分布：

| | 空间 | VMA | 映射量 | 最大连续空洞 | 8GB 预留 |
|---|---|---|---|---|---|
| Linux | 256TB | 1586 | 1.8GB | 239TB | 成功 |
| guest | 256GB | 1040 | 1.7GB | **1.3GB** | 失败 |

两边的分布形态一致：约 1000 个 256KB 匿名 `rw-p`（V8 堆页）在低 256GB 窗口内均匀散开，另有一簇在 234TB 处。差别只在窗口之外还有没有地方。guest 里窗口就是全部空间，撒满之后 `findAvailableLocked`（`third_party/gvisor/pkg/sentry/mm/vma.go:47`）找不到区间，`vma.go:219` 返回 `ENOMEM`。

## V8 侧没有可用的调节手段

散开是 V8 自己的分配策略（每次 mmap 在窗口内取随机地址），且窗口约 255GB、与可用空间大小无关。实测：

| 配置 | 堆页数 | 分布跨度 | 最大空洞 |
|---|---|---|---|
| 默认 | 405 | 255.3GB | 4.9GB |
| `--predictable` | 374 | 255.1GB | 5.7GB |
| `--randomize-all-allocations` | 407 | 257391GB | — |

`--randomize-all-allocations` 默认关闭，作用是“忽略调用方 hint、对所有分配随机化”，打开后跨度从 255GB 涨到 257TB，方向相反。没有开关可以关闭这套随机化；它是 ASLR 类缓解措施，也不应关闭。

反过来，Linux 上 256TB 可用时 V8 仍只用 255GB 窗口，说明窗口是常量而非按比例缩放：**只要 guest 容量大于窗口，窗口之上必然留出空地**。

## 影响面

- 任何在容器里跑的 Node/V8 应用：堆涨起来之后，WebAssembly 内存、以及 `malloc` 的大块请求都可能拿不到连续区间。Node 的 HTTP 栈（undici）在首个请求时实例化 llhttp 的 WASM 解析器，所以表现为“一联网就失败”。
- 其他需要数 GB 连续 `PROT_NONE` 预留的运行时同理（大页预留、内核旁路缓冲区等）。
- 只做小分配的进程不受影响：窗口内空位足够。

## 边界

- 宿主 TASK_SIZE 是 39 位 512GB（`/proc/self/maps` 中 stack 位于 `0x7ff9fd4000`）。1:1 预留要求 guest 容量连同 stub 与保护带一起放进宿主地址空间，因此 guest 容量不可能接近 Linux 的 256TB。
- 恢复路径要求新执行端的容量不低于已承诺上限（`core/pkg/hosted/host/host.go` 的 `CommitCapacity`），容量常量属于镜像格式的一部分，改动需同时确认 checkpoint 兼容口径。

## 可选方向

1. **提高容量到窗口之上**（例如 384GiB）：V8 窗口固定占低 255GB，剩下的空间足以容纳 8GB 级预留。需要确认宿主预留、stub 位置与 checkpoint 兼容。
2. **应用侧提前预留**：在进程启动、空间还空的时候先构造一次 WebAssembly 内存或解析器，之后复用。已在 dsh 上验证有效，但每个用 wasm 的应用都要自己处理。
3. **非 1:1 的地址空间**：让 guest 的逻辑地址空间与宿主映射解耦（影子映射），才能接近 Linux 的可用规模。属于架构级改动。

## 相关位置

| 文件 | 作用 |
|---|---|
| `shim/src/runtime/hosted/attach.rs` | 容量常量与 `ready.capacity` 上报 |
| `shim/src/runtime/memory/address_space.rs` | guest 地址空间对象 |
| `shim/src/runtime/memory/reservation.rs` | 1:1 宿主预留 |
| `core/pkg/sentry/platform/systrap/systrap.go` | `MaxUserAddress()` 取容量 |
| `core/pkg/hosted/host/host.go` | `LogicalCapacity` / `CommitCapacity` |
| `third_party/gvisor/pkg/sentry/mm/vma.go` | 区间查找与 `ENOMEM` |
