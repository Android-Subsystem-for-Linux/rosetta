# 源码一致性与代码发布

[文档目录](../README.md) · [执行模型](execution.md) · [块翻译](translation.md)

guest 代码可能被改写(JIT、动态加载、自修改代码),翻译结果必须跟着失效。正确性对标 Box64 的默认机制:稳定的热链直接运行,只在可能变化的位置局部核对,映射或权限变化按范围失效。

## 状态

```mermaid
stateDiagram-v2
    state "源码稳定且写保护" as Clean
    state "源码已变化" as Dirty
    state "可变代码,入口局部核对" as Checked
    [*] --> Clean: 新译或导入,恢复写保护
    Clean --> Clean: 热链直接运行
    Clean --> Dirty: 写故障 / IC / 映射或权限变化
    Dirty --> Clean: 范围失效,按需重译
    Dirty --> Checked: 不宜保护或持续可变
    Checked --> Dirty: 当前块变化
    Checked --> Checked: 直连 / 回边经过局部核对
```

- 翻译过的源码页被写保护。guest 写这些页会产生写故障,执行端失效该页上的块,解除保护让写入完成。
- 频繁被改写的页不再保护,改为在块入口核对源码指纹。
- 恢复 context 或 syscall 返回时只核对恢复点所在的块。
- `isb` 撤销下一个入口所在源码页上的块及其直连前驱,防止继续命中同页的旧目标。
- 源码页索引覆盖同一内容的多个别名映射。
- 不全量扫描、不启动周期观察线程。guest 改写代码后应按架构要求执行 `ic ivau` 与 `isb`;没有同步的异步改写不保证立即可见,真实 CPU 上同样如此。

## 失效

失效以 generation 为单位推进:

- 目标块失效时,所有直连到它的前驱(发布时直连与延迟直连)一并撤销,前驱退回经入口槽跳转。
- 执行线程看到 generation 变化后清空自己的分支缓存(返回表与目标表),不会再跳到旧入口。
- 旧代码在没有线程执行它之后才回收;执行闸只在跨越原生边界时获取,不在块热路径上加锁。

## 发布

```mermaid
flowchart TB
    Pack["编译结果 / 缓存包"] --> Reloc["重定位到本进程地址"]
    Reloc --> Source["核对候选块的当前源码,恢复写保护"]
    Source --> Batch["合批:最多 64 块 / 1 MiB"]
    Batch --> RW["写入可写视图,此时不可执行"]
    RW --> Fault["建立完整故障回译索引"]
    Fault --> Sync["I-cache 同步"]
    Sync --> Entry["开放入口,写入直连"]
    Entry --> Late["回填等待该目标的延迟直连"]
```

磁盘缓存包不直接执行:重定位、故障回译索引和指令缓存同步全部完成后才开放入口。合批摊薄同步成本。发布时的直连只指向此前已经发布的块;此后发布的目标通过延迟直连回填,详见 [块翻译](translation.md#直接跳转)。Sentry 不解释缓存包内容,也不逐字比较重复的 Store,group/key 规则见 [缓存协议](../storage/cache/protocol.md)。

## executor 复用

executor 回到空闲池再借出时,按上游 systrap 的原有 unmap/mprotect 驱动本地清理:映射、源码页索引、generation、旧代码与分支缓存。清理不完整就让这个 executor 退役,不借助内核通知、systrap 写入协调、共享字段或重置 RPC。
