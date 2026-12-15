# DBT 持久磁盘缓存瘦身、压缩与正确性加固计划（Agent 上下文）

本文件属于 `docs/todo/`，记录 `code_cache/shim/` 持久翻译缓存瘦身与压缩方案的源码审计、业界对标、真实样本基准实测、Bazel 依赖治理与分阶段实施路线，供后续代理直接接手执行；实施完成或明确放弃后按仓库约定删除。

---

## 0. 方案总览（图示）

### 单包瘦身漏斗（以 A64 实测为例）

```mermaid
flowchart LR
    A["现状 Artifact::encode()<br/>1,719 B (100%)<br/>恢复表 52% · 代码 29% · 源码 10%"] -->|"第一刀：结构瘦身<br/>删 source/target + 恢复表改 CompactPayload"| B["瘦身净载荷 CachedPackage<br/>1,270 B (74%)"]
    B -->|"第二刀：Zstd L3 + 64 KiB 统一字典<br/>(不重排，保留指令模板连续匹配)"| C["最终落盘 SHC2 载荷<br/>483 B (28%，省 72% / ~3.5x)"]
    B -.->|"实测证伪：4 字节分面重排"| X["519 B (+2.1~3.7 pp 变大)<br/>已废弃"]
    style C fill:#d4edda,stroke:#28a745
    style X fill:#f8d7da,stroke:#dc3545
```

### 改造后读写链路（零解码直通 L1）

```mermaid
flowchart TB
    subgraph Read["命中读路径（同步，锁外解压，零解码直通 L1）"]
        R1["try_lock 查键表 + pread 单包"] --> R2["立即释锁"]
        R2 --> R3["线程局部复用 DCtx + DDict 解压<br/>(~1.2 µs，比裸 Zstd 快 1.8x)"]
        R3 --> R4["5 项安全校验<br/>必要时原地 patch 重定位"]
        R4 --> R5["跳过 points/layouts 解码<br/>位置无关 CompactPayload 直通 L1 Executable"]
    end

    subgraph Write["未命中写路径（完全异步，批量追加）"]
        W1["编译产出 + 编码 L1 CompactPayload"] --> W2["直接打包 CachedPackage<br/>送入队列 (容量 256)"]
        W2 --> W3["后台 shim-cache 线程<br/>批量拉取最多 32 条"]
        W3 --> W4["锁外 Zstd L3 + CDict 压缩 (~2.5 µs)<br/>未缩小则回退原样 Raw"]
        W4 --> W5["单次 flock (校验 lock inode 防清缓存失效)<br/>批量追加到 SHC2 当前代"]
    end
```

### 三阶段落地与 Bazel 合规依赖结构

```mermaid
flowchart LR
    S1["阶段一：修 Bug + 格式瘦身<br/>1. 修 atomic_resumes 误校验<br/>2. 修清缓存后 flock inode 失效<br/>3. CompactLayout 全相对偏移<br/>4. CachedPackage 直通 L1 + 批量写"] --> S2["阶段二：合规接入 libzstd 1.5.7<br/>MODULE.bazel + zstd.BUILD.bazel<br/>→ 独立 16KB 对齐 libzstd.so<br/>→ bindgen 零手写 FFI → framework/zstd<br/>(shim 保持 zero unsafe)"]
    S2 --> S3["阶段三：字典 + SHC2 上线<br/>1. 离线训练单一 64 KiB 统一字典<br/>2. 存为 dict.rs 自动进编译器指纹<br/>3. 升级 SHC2 + Promote 零重压透传<br/>4. 真机冷/热启动 A/B 验收"]
```

---

## 1. 核心结论与被证伪的初始假设

本计划经过三路并行核查（源码架构审计、5,200 个真实 `shim` 编译块基准实测、Bazel/NDK 依赖门禁审计）及业界工程对标，**确认「结构瘦身 + 零解码直通 L1 + Zstd L3 + 静态 64 KiB 统一字典」完全可行且收益显著**，同时**证伪并修正了 4 项初始假设**，并定位到 **2 个既有线上 Bug**。

### 1.1 被证伪或修正的假设

| 初始假设 | 实证结果 | 根因与决策 |
| --- | --- | --- |
| **对 A64 `code` 段做 4 字节分面重排（NEON Byte-Shuffle）可免费提升压缩率** | **证伪（全面负收益）** | 实测在完整瘦身包与单独 `code` 段上，无论配 LZ4、裸 Zstd 还是 Zstd+字典，4 字节分面均使体积**反而增大 6.1%～13.6%**（单独 `code` 段增大 6.11～11.43 个百分点）且拖慢解压。DBT 发射的 A64 机器码富含跨指令固定模板（寄存器搬运、状态帧读写、地址窗口掩码、出口桩），按字节分面打散了 LZ77/字典的 4～16 字节连续匹配。**彻底放弃 Byte-Shuffle。** |
| **磁盘体积大头是重复存储的 `source` 字节（原估 20%～35%）** | **修正** | 实测 `points` + `layouts` 占 `Artifact::encode()` 的 **51.63%（A64）** 与 **45.37%（x64）**，超过 `code` 本身；`source` + `target` 合计仅占 **10.28%（A64）** / **8.23%（x64）**。把恢复表改为 `CompactPayload` 才是压缩前瘦身的主力（单项缩减恢复表 28.57%～33.71%）。 |
| **现有 `RecoveryTable::encode`（`CompactPayload`）已可直接落盘并零重定位直通 L1** | **现状不成立（需改造）** | `runtime/core/shim/src/backend/artifact/recovery.rs` 的 `CompactPayload` 仅将 `StatePoint.pc` 转为相对 `entry` 偏移，但 `layouts` 字段原样序列化了 `Layout`，其中 `Location::GuestPc(u64)` 与 `complete_atomic.{pc, next_pc}` 仍为绝对 guest PC，跨页 `rebase_to` 时会还原错误地址。必须将 `CompactLayout` 内全部绝对 PC 统一转为相对 `entry` 的 `i64` 偏移。 |
| **按 `group` 目录在线训练 `dict` 文件自适应负载** | **高风险（放弃，改用静态内置字典）** | 多 executor 并发场景下在线训练引入 4 个并发/崩溃坑：无锁读者可见性、`Promote` 原样复制旧包导致字典版本冲突、平台清 `code_cache` 后内存脏字典、以及 `PENDING_COMMANDS = 64` 队列在 50–300 ms 训练停顿期间必然打满丢包。实测**单份静态内置 64 KiB A64+x64 统一字典**在跨二进制未见验证集上与分 ISA 字典差距不足 1 个百分点（A64 差 0.03 pp、x64 差 0.96 pp），且完全零运行时训练复杂度。 |

### 1.2 审计顺带发现的 2 个既有线上 Bug（须优先修复）

1. **`Artifact::decode` 误校验 `atomic_resumes` 导致 x64 原子块缓存命中几乎全被拒**（`runtime/core/shim/src/backend/artifact.rs:317-325`）：
   - 现状代码将 `atomic_resumes: Vec<(u64, u32)>` 的第二项（实际是 `code` 尾部的字节偏移）误判为 `layout index`，并与 `artifact.layouts.len()` 比较，几乎必然触发 `"invalid artifact atomic resume"`。
   - 正确校验应为：`pc` 严格递增（保证 `Executable` 二分查找），且 `offset.is_multiple_of(4) && (offset as usize) < code.len()`；同步修正 `artifact.rs:462-469` 的旧测试断言。
2. **Android 平台清空 `code_cache` 后多 executor 写互斥 `flock` 失效**（`runtime/core/shim/src/runtime/cache.rs:410`）：
   - `Cache::run` 仅启动时打开一次 `lock` 文件并永久持有该 FD。平台清空 `code_cache/shim/<group>/` 后，`Store::refresh()` 检测到 `unlinked()` 会重建目录与新一代文件，但旧 executor 的 `lock` FD 仍指向已被 unlink 的旧 inode，新旧进程锁在不同 inode 上，并发写会直接破坏 `.data`/`.index`。
   - 修复方式：`Cache::append` 获取 `flock` 后核对 `lock` FD 的 `(st_dev, st_ino)` 是否与当前 `directory.join("lock")` 路径一致（或 `nlink() > 0`），不一致则重新 `open_lock` 并重试加锁。

---

## 2. 业界成熟工程对标与实测基准数据

### 2.1 业界成熟工程参照

| 项目 | 持久缓存形态与压缩策略 | 对本方案的启示 |
| --- | --- | --- |
| **Box64 DynaCache** | 按 ELF/DLL 文件存储（`BOX64_DYNACACHE_MIN=30KB`），支持 ZLib 压缩 | 按大文件批量序列化适合 ZLib；Rosetta 是按块 ~1.7 KiB 随机 `pread`，不适用无字典 ZLib |
| **FEX-Emu 2609** | 自定义追加式 FOZ 数据库（`FEX_DISKCACHE=1`），Issue #5125 跟踪落盘压缩 | 追加式单库 + 崩溃截断思路与 Rosetta Bitcask 一致 |
| **Mesa Shader Cache** | 曾推单文件 FOZ，2025 年因索引检索开销回退多文件/Mesa-DB | 验证了 Rosetta 进程内 `HashMap` 键表（~40 B/项）+ 追加索引设计的正确性，不应为提高压缩率合并成 64 KiB 固实块（会导致冷启动 20–30× 读/解压放大） |
| **Meta / RocksDB（`facebook/zstd#1289`）** | 1–4 KiB 随机块采用单一热 `ZSTD_DDict` + 复用 `DCtx` | **关键约束**：必须保持单一热 `DDict` 让熵表常驻 L2 缓存；多字典冷切换会让 1 KiB 块解压吞吐暴跌 ~65%。zstd 1.5.7 另对小块与字典压缩提速 +10%～15% |
| **Cloudflare 缓存转码 / Next.js Turbopack** | 层间透传压缩字节不重编码、对不可压缩小对象跳过压缩；正文用 Zstd | 与 Rosetta `Command::Promote(key, payload)` 零重压透传天然契合，加“压缩未缩小则原样存”兜底即可零负优化 |

### 2.2 真实样本 `Artifact::encode()` 字节拆解

基准环境：Apple M5（`darwin_arm64`），直接链接仓库 `libshim` 编译真实 ELF/Mach-O 代码段（全部过滤 `instruction_count >= 8`，采用真实 Linux PIE 64 位地址 `0x55_1000_2000`～`0x55_9999_4000`），样本含 **A64 2,500 块**（`libshim.so`、`zstd`、`lz4`，均长 25.1 指令）与 **x64 2,700 块**（`sqlite3`、`zsh`、`curl`、`awk`、`tar`，均长 30.3 指令），逐字节核对 `sum == Artifact::encode().len()`：

| 字段 | A64 占比 | A64 均值 (B/包) | x64 占比 | x64 均值 (B/包) |
| --- | ---: | ---: | ---: | ---: |
| `points` | **37.87%** | 481.5 | **37.44%** | 704.2 |
| `code` (postcard) | **29.33%** | 373.0 | **38.56%** | 725.1 |
| `layouts` | **13.76%** | 175.0 | **7.93%** | 149.1 |
| `source` | **9.26%** | 117.7 | **7.49%** | 140.8 |
| `guest_pc_relocations` | 3.68% | 46.8 | 3.92% | 73.7 |
| `exit_slots` | 2.87% | 36.5 | 2.43% | 45.7 |
| `envelope` (16B xxh3) | 1.26% | 16.0 | 0.85% | 16.0 |
| `target` | 1.02% | 13.0 | 0.74% | 14.0 |
| `entry+ic+chain+rebase` | 0.79% | 10.0 | 0.53% | 10.0 |
| `atomic_resumes` + `deferred` | 0.16% | 2.0 | 0.10% | 2.0 |
| **合计 (`Artifact::encode()`)** | **100.00%** | **1,271.6** | **100.00%** | **1,880.5** |

- 仅去 `source` + `target`：压缩前缩减 **-10.28%（A64）** / **-8.23%（x64）**。
- `points` + `layouts` 改用 `CompactPayload`：恢复表本身缩减 **-28.57%（A64）** / **-33.71%（x64）**。
- 完整瘦身（保留 16B xxh3）：压缩前缩减 **-24.88%（A64）** / **-23.42%（x64）**。

### 2.3 跨二进制独立验证集横向压缩基准（`libzstd 1.5.7` / `liblz4 1.11.1`，`cc -O3`）

为防止过拟合，训练集与验证集严格跨二进制隔离：A64 训练=`libshim.so`（1,500 块）、验证=`zstd`+`lz4`（1,000 块，基线均长 1,719.0 B）；x64 训练=`sqlite3`+`zsh`（1,800 块）、验证=`curl`+`awk`+`tar`（900 块，基线均长 1,491.1 B）。表中体积为净压缩载荷（不含外部 16B xxh3），耗时为复用 `CCtx+CDict` / `DCtx+DDict` 的 10 轮均值：

| 方案 | A64 占基线 (均长) | A64 压缩 / 解压 | x64 占基线 (均长) | x64 压缩 / 解压 |
| --- | ---: | ---: | ---: | ---: |
| (a) 原始 `Artifact::encode()` | 100.00% (1,719 B) | — | 100.00% (1,491 B) | — |
| (b) 瘦身无压缩（净载荷） | 73.90% (1,270 B) | — | 74.04% (1,104 B) | — |
| (c) 瘦身 + LZ4 block | 45.99% (791 B) | 1.49 / **0.38 µs** | 49.23% (734 B) | 0.95 / **0.22 µs** |
| (d) 瘦身 + 裸 Zstd L3 | 36.36% (625 B) | 5.46 / 2.42 µs | 40.43% (603 B) | 5.30 / 2.04 µs |
| (e) 瘦身 + Zstd L3 + 64K 分 ISA 字典 | **28.07%** (483 B) | 2.64 / 1.26 µs | **27.07%** (404 B) | 2.28 / 1.34 µs |
| **(e') 瘦身 + Zstd L3 + 64K 统一字典** | **28.10%** (483 B) | **2.56 / 1.21 µs** | **28.03%** (418 B) | **2.07 / 1.08 µs** |
| (f) 瘦身 + `Shuf4(code)` + Zstd L3 + 64K | 30.20% (+2.13 pp) | 2.75 / 1.30 µs | 30.76% (+3.69 pp) | 2.58 / 1.48 µs |

- **关键观察**：加 64 KiB 字典后，Zstd L3 不仅总体积压到原始的 **~28%（含 16B xxh3 约 29%，~3.45×～3.55× 总缩减；同应用分布可达 23.4%～23.9%，~4.2×）**，而且因跳过每包重建 FSE/Huffman 表，压缩比裸 Zstd 快 **2.1×～2.3×**、解压快 **1.5×～1.9×**。
- **训练饱和点**：`ZDICT_trainFromBuffer` 仅需 **500～1,000 个样本**即可基本饱和（耗时 18～44 ms），32 KiB 与 64 KiB 字典差距仅 0.02～0.34 pp，128 KiB 边际收益不足 0.6 pp，选 **64 KiB 单一统一字典**性价比最高。

---

## 3. 目标架构与设计要点

### 3.1 阶段一：Bug 修复、位置无关恢复表与零解码直通 L1

1. **修复两处既有 Bug**：
   - 修复 `artifact.rs:317-325` 的 `atomic_resumes` 校验（改为校验 `code` 4 字节对齐与 `< code.len()`）及对应测试；
   - 修复 `cache.rs:410` 的 `lock` FD 失效问题（加锁后比对 `(st_dev, st_ino)` 并在目录被平台清空重建时重开 `lock`）。
2. **补齐 `source.reads()` 缓存拦截**：
   - 在 `Cache::candidate` 与 `Cache::store` 中，与 `source.execution_entry().is_some()` 并列显式过滤 `!source.reads().is_empty() || source.reads().bridge().is_some()`，确保折叠数据产物绝不进入或误命中持久缓存。
3. **改造 `CompactPayload` 为 100% 位置无关（rebase-invariant）**：
   - 在 `runtime/core/shim/src/backend/artifact/recovery.rs` 中引入 `CompactLayout`，统一通过遍历辅助函数将 `Layout` 内全部绝对 PC——`Location::GuestPc(u64)`、`X64AtomicCompletion.{pc, next_pc}` 以及 `Value::GuestPc(u64)`（覆盖 `bindings`、`tls`、`fpcr`/`fpsr`、`complete_binary`、`x64_flags`、`complete_vector`、`complete_atomic`）——按 `pc.wrapping_sub(entry) as i64` 编码；
   - `RecoveryTable::decode(entry, bytes)` 使用 `entry.checked_add_signed(delta).ok_or(RecoveryError::Encoding)?` 还原，保证跨页重定位与溢出语义完全等价。
4. **引入精简磁盘包 `CachedPackage` 并直通 `Executable`**：
   - 磁盘包结构（替代持久化路径上的 `Artifact::encode/decode`）：
     - `source_start: u64`（用于计算页对齐 `delta` 及 `rebase_safe == false` 时的同址判定）
     - `rebase_safe: bool`
     - `code: Vec<u8>`
     - `recovery: Box<[u8]>`（即位置无关 `CompactPayload`）
     - `chain_offset: Option<u32>`
     - `atomic_resumes: Vec<(i64, u32)>`（相对 `source_start` 的 guest PC 偏移 + `code` 内字节偏移）
     - `guest_pc_relocations: Vec<GuestPcRelocation>`（可选将 `value` 改为相对 `source_start` 的 `i64`，压缩前可再省 ~3%–4%）
     - `exit_slots: Vec<ExitSlot>`（同上，可选相对偏移）
   - **未命中路径**：`Compiler::compile_block` → `artifact.encode_recovery()` 得到 `recovery: Box<[u8]>` → 发布 L1 `Executable`；落盘时直接打包已编码的 `recovery` 送入 `Command::Store(Box<CachedPackage>)`，不再把庞大的 `Vec<StatePoint>` / `Vec<Layout>` / `Source` 副本滞留在通道队列中。
   - **命中路径**：`Cache::candidate` 在 `try_lock` 内 `pread` → **释锁后**校验 XXH3-128、解压、反序列化 `CachedPackage` → 执行 5 项必保安全校验（`code` 非空且 4B 对齐、`chain_offset` 合法、`atomic_resumes` 递增且 4B 对齐、`guest_pc_relocations` 合法且在 `delta != 0` 时原地 patch、`exit_slots` 8B 对齐且全 0）→ **跳过 `points`/`layouts` 解码与 `encode_recovery`，直通 `Arena::publish_cached` → `Executable::new`**（`#[cfg(any(test, feature = "emission"))]` 下按需调用 `RecoveryTable::decode` 供诊断检查）。
5. **写入线程批量排空与配额校准**：
   - `Cache::run` 收到首条命令后用 `try_recv()` 批量排空（如最多 32 条），在**锁外**完成编码与压缩，再取一次 `flock` + 一次 `refresh()` 连续追加，显著降低系统调用频次并避免 `store` 锁竞争导致 `candidate()` 的 `try_lock()` 误判未命中；
   - 将 `PENDING_COMMANDS` 从 64 提升至 256（单条命令已不含 `points`/`layouts`/`Source`，内存占用更低）；
   - 同步评估 `Budget::DEFAULT`（目前 `512 MiB / 262,144` 包）：单包均长从 ~1.7 KiB 降至 ~500 B 后，半代 `131,072` 包仅占 ~64 MiB，会在远低于 256 MiB 时触发轮换；按实际目标磁盘上限（例如 256 MiB / 524,288 包，或维持 512 MiB / 1,048,576 包，注意键表约 40 B/包）同步调整并注明依据。

### 3.2 阶段二：Bazel 合规接入 `libzstd 1.5.7` 与薄封装 `framework/zstd`

**硬红线**：禁止在 `Cargo.toml` 引入 `zstd-sys` / `zstd-safe`（违反 `AGENTS.md` “未 fork C 库统一走 `MODULE.bazel` + `bazel/overlays/` 且上游原生形态为 `.so` 的库须拆分独立 `.so`”铁律，且破坏 BuildBuddy RBE 缓存与符号审计）。

完全复刻仓库现行 `@libyuv`（`MODULE.bazel:91-96`、`bazel/overlays/libyuv.BUILD.bazel`）与 `framework/mimalloc` 范式：

1. **第三方源码与独立动态库**：
   - 在 `MODULE.bazel` 通过 `remote_deps.archive` 固定上游 `zstd` 1.5.7 归档及 SHA-256（BSD-3-Clause / GPLv2 双许可，兼容 GPL-3.0）；
   - 新增 `bazel/overlays/zstd.BUILD.bazel`：仅编译 `lib/common/*.c`、`lib/compress/*.c`、`lib/decompress/*.c`（运行时零 `dictBuilder` 冗余；另提供一个 host-only 目标编译 `lib/dictBuilder/*.c` 供离线训练工具使用）；Android 目标加 `-Wl,-z,max-page-size=16384`、`-Wl,-soname,libzstd.so`、`-fvisibility=hidden` 并接入 `android_elf_audit`；macOS/Linux 宿主同步提供 `.dylib`/`.so` 供单测。
2. **零手写 FFI 的薄 Rust crate `framework/zstd`**：
   - 作为 workspace 成员新增 `framework/zstd`，复用全仓单一 `@crates//:bindgen` + NDK `libclang` 从 `zstd.h` 生成 `OUT_DIR/zstd_sys.rs`（零手写 `extern "C"`，直接通过 `//bazel/lint:no_handwritten_c_ffi` 与 `//bazel/lint:no_duplicate_deps`）；
   - 对外仅暴露安全 Rust API：`CDict`、`DDict`、基于 `thread_local!` 复用的 `CCtx`/`DCtx`、单帧块压缩/解压（配置 `ZSTD_f_zstd1_magicless` + 关闭帧内 checksum + `ZSTD_DCtx_refDDict` 零拷贝引用只读字典）；
   - `runtime/core/shim/src/backend/` 与 `runtime/core/shim/src/runtime/cache.rs` 继续保持 `#![forbid(unsafe_code)]`，零 `unsafe` 扩散。
3. **APK 组装与许可证审计**：
   - `runtime/core/shim/BUILD.bazel`：`libshim_so` 的 `extra_providers` 加入 `:libzstd_so`；
   - `app/BUILD.bazel`：`_NATIVE_LIBS` 加入 `libzstd.so`，`_STORED_ASSET_FILES` 加入 `licenses/core/zstd-LICENSE.txt`；
   - 同步更新 `docs/development/third-party.md` 与 `docs/development/building.md`（APK `lib/arm64-v8a/` 原生库清单）。

### 3.3 阶段三：静态 64 KiB 统一字典、格式切换（`SHC2`）与零负优化兜底

1. **离线训练单一 64 KiB 统一字典**：
   - 在 `tools/` 下提供可复现的宿主训练入口：对代表性 A64 + x64 二进制（各 ≥ 1,000 个 `instruction_count >= 8` 块）生成 `CachedPackage` 净载荷，调用 `ZDICT_trainFromBuffer` 训练单一 64 KiB 字典，产出 Rust 字节数组模块 `runtime/core/shim/src/runtime/cache/dict.rs`；
   - 因为是 `.rs` 文件，天然被 `runtime/core/shim/build.rs`（`collect_sources`）与 `BUILD.bazel`（`_SHIM_FINGERPRINT_SRCS`）自动纳入 `SHIM_COMPILER_FINGERPRINT`，每次更新字典自动切换缓存 group 目录，零陈旧字典风险。
2. **包头与编码自描述（`SHC2`）**：
   - 将 `cache.rs:30` 的 `RECORD_MAGIC` 从 `SHC1` 升为 `SHC2`（双保险隔离旧缓存）；
   - 负载信封采用 `[xxh3_128(16B) | codec(1B) | raw_len(u32 LE, 4B) | body]`：`codec = 0` 表示未压缩原样，`codec = 1` 表示 Zstd L3 + 内置 64 KiB 字典；
   - 写入时若压缩后体积未严格小于原始长度（或原始长度 < 128 B），自动回退 `codec = 0` 原样落盘，保证零负优化；
   - `Command::Promote(key, payload)` 继续直接透传原始磁盘 `payload`，零解压零重压。
3. **零 C 依赖极简备选档（仅在阶段二暂缓时启用）**：
   - 若希望先不引入 `libzstd.so`，阶段一完成后可直接用纯 Rust `@crates//:lz4_flex`（`default-features = false`，仅 block 模式）接入 `codec = 2`，实现基线 ~46%–49% 体积与 0.22–0.38 µs 极致解压，后续随时无缝切换到 Zstd+字典。

---

## 4. 验收标准与文档同步清单

1. **全仓质量门**：
   - `bazel test --build_tests_only //...` 全绿（含 `no_duplicate_deps`、`no_handwritten_c_ffi`、`rustfmt_test`、Clippy `-Dwarnings`、`android_elf_audit`、`rosetta_*_audit_test` 及 `shim` 全部宿主单测）；
   - `bazel build //app:rosetta_debug //app:rosetta_release` 通过。
2. **重点回归单测**：
   - `CompactLayout` 跨页重定位等价性测试（覆盖 `Location::GuestPc` 与 `complete_atomic.{pc, next_pc}`）；
   - 含 `atomic_resumes` 的 x64 产物落盘 → 命中 → 重定位 → 恢复端到端测试；
   - `source.reads()` 折叠数据产物不入缓存、不误命中测试；
   - 模拟平台清空 `code_cache` 后多进程并发追加不损坏 `.data`/`.index` 的测试；
   - `SHC2` 压缩/未缩小回退 `Raw`/`Promote` 透传/损坏包头与校验和拒绝测试。
3. **真机 A/B 实测（release APK，多核，写清设备与提交 SHA）**：
   - 同一 workload（如 Node.js 冷启动 + x64 代表程序）对比改造前后的 `code_cache/shim/` 磁盘占用、平均单包字节数、L2 命中率、冷/热启动端到端耗时与 `simpleperf` 解压 CPU 占比；
   - 同步更新 `docs/subsystems/execution/cache-and-coherence.md`（持久缓存布局、压缩与预算）、`docs/development/third-party.md` 与 `docs/development/building.md`。
