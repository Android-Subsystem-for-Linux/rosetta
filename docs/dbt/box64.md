# Box64 / x64 执行与适配

[文档目录](../README.md) · [初步性能](x64-performance.md) · [源码一致性](consistency.md)

## 执行链

```mermaid
flowchart LR
    X["x86_64 ELF"] --> B["现有 binfmt<br/>assets 中的 Box64"]
    B --> J["Box64 生成的 arm64 代码"]
    B --> A["a64shim<br/>地址 / TLS / syscall"]
    J --> A
    A --> CPU["arm64 CPU"]
    A <-->|"既有 systrap"| K["Sentry / gVisor"]
```

现有 binfmt 识别 x86_64 ELF，选择 `/sys/kernel/x64loader/box64`。Box64 本体、包装库与生成代码都经过 a64shim。资源由 APK assets API 装入只读 guest tmpfs；`/var/cache/x64loader` 仍是普通 rootfs 路径。

Box64 自身的 ELF interpreter 与 `DT_RPATH` 指向同一资源树的原生库。它包装 x64 `execve` 时会直接重启 ARM64 Box64，内核不会再次匹配 x64 binfmt；因此原生库装载必须能在空环境下完成，不借覆写 guest 的 `LD_LIBRARY_PATH` 维持。

产品使用固定的 Box64 `0.4.3-3+dfsg-1` 预编译成品，版本与边界见[Box64 成品资源](box64-assets.md)；glibc 为 `2.44-2`。Box64 将代码与管理数据放入同一可执行分配，见[布局](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/dynarec/dynarec_native.c#L759-L784)与[RWX 分配](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/custommem.c#L1780-L1838)。修改同页数据不等于修改指令。

## JIT 页恢复

稳定下来的 JIT 代码恢复直接执行，保持既有代码改写语义；完整规则见[源码一致性](consistency.md)。

```mermaid
flowchart TB
    Fast["源码写保护<br/>直接执行热代码"] -->|"写入触发故障"| Check["范围失效 / 解除保护<br/>入口与回边核对源码"]
    Check -->|"64 次核对成功"| Gate["退出执行读闸<br/>暂停并取得写闸"]
    Gate --> Verify["重查块身份 / 映射<br/>保护全部可写别名"]
    Verify -->|"保护成功且源码一致"| Retire["清除这些页的可变标记<br/>范围退役旧块及直连前驱"]
    Retire -->|"正常编译与发布"| Fast
    Verify -->|"保护失败"| Keep["保留源码检查<br/>本版本不再尝试恢复"]
    Verify -->|"源码变化"| Changed["正常范围失效<br/>按新源码编译"]
    Keep -->|"源码或映射变化"| Changed
```

| 规则 | 契约 |
|---|---|
| 资格缓存 | 是否值得采样只由该块的不可变源码决定；每个发布版本惰性解码一次，结果留在块内，不进入磁盘包 |
| 尝试时机 | 仅现有 `SourceCheck` 冷边界成功核对后计数；首次取块、写故障重试不计。64 是初始性能参数，不是“源码稳定”的证明 |
| 有限状态 | 计数和一次尝试状态跟随当前 `BlockId`；每版本最多尝试一次，退役即释放，不新增按文件或页增长的统计表 |
| 锁与身份 | 先释放执行读闸，再按现有 mutation → pause → cache 写闸 → Memory 锁顺序进入；重查块身份、映射及别名，旧候选不操作新版本 |
| 成功条件 | 当前块所有实际源码段涉及的可写别名均受保护，保护后再次读源码一致，才能移除相应可变状态；不改变 guest 的权限记录 |
| 退役与发布 | 策略变化涉及的源码页及其别名走已有范围失效；覆盖内联使用者、直连前驱、入口、返回地址缓存与故障索引。新块按正常 W^X/I-cache 顺序发布 |
| 部分失败 | 未成功保护的别名仍要求源码检查；已施加的临时保护继续由现有写故障机制管理，不将失败标为成功，不增加独立恢复系统 |
| 继续写入 | 未来写入再次触发现有故障、解除保护和范围失效；不能根据计数、Box64 身份或上次字节相同而跳过它 |

频繁写入可能增加写故障与重编译；多个执行线程暂停也有成本，需要实测。恢复范围只限当前候选实际使用的源码页；不扫描全部代码，不增加线程、定时器、内核通知或 RPC。保护失败的版本继续检查，不反复尝试；映射或源码变化后的新版本重新选型。

## 验证与边界

设备探针实际执行同页重复 IC、源码未变的 ISB、真实改码、两种 RW/RX 别名建立顺序、并发发布、保护失败及故障现场。无旧译码与源码未变的维护路径、最终复核和发布共用的临界区见[源码一致性](consistency.md#并发发布与后建别名)。

真机 A/B 与运行热点集中在[性能报告](x64-performance.md)，x64 验收使用[Box64 官方测试集](../development/x64-validation.md)。gVisor x64 baseline 仅保留为主动诊断能力，不是验收门槛。局部探针收益不代替普通程序的整体性能，也不折算成官方测试通过。

Box64 身份用于确认执行链与性能归因；当前不新增跨语言“可信 Box64”标志。优化以实际指令与映射为依据，不直接执行其原始 A64 JIT，不绕过 B+G、TLS/syscall 虚拟化，不关闭源码一致性或降低 Box64 默认的正确性选项。

验收目标是对 Box64 成品透明，不要求替 Box64 补齐全部 x64 Linux 语义。上游能力缺口、未定位失败与本系统回归分别记录，不能用“上游限制”代替实际定位；具体边界见[Box64 成品资源](box64-assets.md)。
