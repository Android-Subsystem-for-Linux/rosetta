# 源码一致性与代码发布

[执行](dbt-execution.md) · [缓存](cache-storage.md) · [参考](cache-source-study.md)

**正确性对标Box64默认机制：稳定热链直接运行，可变代码局部核对，映射变化按范围失效。**

```mermaid
stateDiagram-v2
    state "源码稳定且保护成功" as Clean
    state "源码已变化" as Dirty
    state "可变代码，入口局部核对" as Checked
    [*] --> Clean: 新译/导入，恢复保护
    Clean --> Clean: 热链直接运行
    Clean --> Dirty: 写故障/IC/映射或权限变化
    Dirty --> Clean: 范围失效，按需重译
    Dirty --> Checked: 不宜保护或持续可变
    Checked --> Dirty: 当前块变化
    Checked --> Checked: 直连/循环回边经过局部核对
```

恢复context/syscall只核对恢复块；ISB撤销下一入口所在源码页及直连前驱，防止继续命中同页旧目标。源码页索引覆盖别名，未影响入口时保留跳转提示。保留有界中断出口与在用代码回收，不全量扫描、不启动1ms源码观察线程，不保证任意异步外部改写立即可见。

```mermaid
flowchart TB
    Pack["不可变PIC多块包"] --> Import["后台解码 / 填入本进程地址"]
    Import --> Source["仅核对候选块当前源码 / 恢复保护"]
    Source --> Batch["最多64块 / 1MiB"]
    Batch --> RW["写入代码时不可执行"]
    RW --> Fault["建立完整故障回译索引"]
    Fault --> Sync["W^X发布 / 跨核I-cache同步"]
    Sync --> Entry["开放入口和直接链接"]
```

源码核对只发生在导入/恢复块/可变入口等需要的位置，不在稳定热链逐字节比较。sentry不解释包内DBT内容、不对重复Publish逐字比较；不同group/key规则见 [缓存协议](cache-dbus-protocol.md)。

不直接执行磁盘包；重定位、完整故障索引和指令缓存同步完成后才开放入口。批次摊薄同步，直连只指向此前准备的块，保留轮询预算和前驱撤销规则。

executor复用时，原unmap/mprotect驱动本地映射、源码页索引、generation和旧JIT/返回提示清理。清理不完整就退役，不借助内核通知、systrap写入协调、共享字段或reset RPC。
