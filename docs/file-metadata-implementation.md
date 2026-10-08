# 身份与统一元数据 · 实施与验收 review

[本轮一次性总 review](target-review.md) · 专题详情以总稿统一裁定。

[总览](guest-identity-review.md) · [扩展契约](file-metadata-extension.md) · [总体验收](acceptance.md)

**按已批准总 review 实施最小钩子与树外后端。宿主信息来源出现真实缺口时单独提交裁定；允许破坏性替换，卸载重装空库，不做迁移或适配。**

```mermaid
flowchart LR
    Review["目标与具体钩子 review"] --> Hook["可选接口 + nil 默认路径"]
    Hook --> Core["Sentry 树外 Store / 事务 / 缓存"]
    Core --> Life["创建 / 别名 / 退役 / 特权清除"]
    Life --> Clean["旧模型与生成物彻底清理"]
    Clean --> Point["定点 / 质量 / 性能"]
    Point --> Freeze["卸载重装 / 冻结产物"]
    Freeze --> All["全部失败项 + 完整255"]
```

| 交付 | 具体范围 / 验证 |
|---|---|
| 钩子 review | 按扩展契约逐个列原函数、插入位置、必要性、锁/引用、nil 路径与 error 语义；不批量重写内部访问器 |
| 信息来源 | 原 Walk/FStat 的真实 dev/ino 与初始属性；原 FD 捐赠/本地引用的可用性；目录/符号链接、宿主管理信息来源；inode 生命周期按 Samba/fakeroot 的已裁定边界 |
| 树内接入 | 仅 gofer 客户端可选接口/钩子及状态生成物；通用 auth/VFS 算法保持原样；无 DB 实现或新消息 |
| 树外实现 | core/pkg/sentry/extensions/filemetadata；本地类型、单个 Sentry Store、file_inodes/file_xattrs、共享快照与有界缓存 |
| 启动接入 | Sentry 使用已有 containerId/dbFile；Gofer 不接收 DB/CID 元数据引导；移除 GoferBootstrap/initialize 及相关生成物 |
| 保留目标 | 虚拟初始 namespace、直接 Gofer rootfs、原 VirtualOwner stdio、独立 tmpfs、assets API → 内存 blob/独立 guest 资源 tmpfs，装载后只读、随 Kernel 释放 |
| 资源 review | [assets-only 供给](runtime-assets.md)；撤销 Prepare/Bundle、Sentry.Boot 解包调用、system-runtime 宿主目录/bind；删除环境变量目录入口，非 Go mobile 测试经统一 Resources 使用同源 embed |
| 清理 | 新增 LISAFS 元数据/xattr RPC、协议模型、对应生成物；Gofer DB/Provider；旧 xattr_overlay/分散 store、宿主 fallback、旧 root overlay 与默认子 namespace |

```mermaid
flowchart TB
    Config["同一接入点"] --> None["无扩展"]
    Config --> Enabled["有扩展"]
    None --> Equal["原结果 / errno / 目录操作 / FD / 锁行为"]
    Enabled --> Local["DB 事务 / 原权限 helper / 本地 xattr"]
    Enabled --> Wire["上游 LISAFS 原消息"]
    Local --> Tests["独立定点验证"]
    Equal --> Tests
    Wire --> Tests
```

| 定点验证 | 必须覆盖 |
|---|---|
| 默认路径 | nil 扩展与原上游对比；无查询 DB、无新增 RPC、无属性转换；目录/文件/FD/失败结果保持 |
| 元数据 | 宿主真实属性前后不变；guest 初始域/子 namespace；chmod/chown、ACL mask/继承、xattr size/flags、capability exec/清除 |
| 文件操作 | mode000 创建可取得原数据 FD；登记失败回滚；混合 SetStat 的部分成功；宿主拒绝、OCI readonly、非 owner 反例、无 COW |
| 生命周期 | hardlink/多挂载别名、rename 覆盖、最后 unlink/open FD、扩展按同一 container_id 重开/分区删除、Supervisor 认养；stopped 容器按[进程生命周期](process-lifecycle.md)处理；确认新建清旧、正常删除/覆盖/失败的记录处理；外部绕行限制不作为全识别验收项 |
| 性能与 DB | 冷导入、热权限、普通 I/O、创建/元数据更新的 SQL/RPC 计数和延迟；锁忙/空值/错误；Room 同库建表与分区清理 |

硬检查：pkg/lisafs 对所选上游基线的 diff 为空；无新增 MID、协商、布局、编码或魔法 xattr。其他已有 Android 接入补丁独立审计，不混入本次扩展。

完成接入后运行 ./gradlew qualityCheck --warning-mode fail，API26/36 实际 AMS 路径、差分与性能验证；再重跑全部失败项，冻结同一产物执行全部255，至少229 PASS且历史通过项同输入逐项零回退。不删 capability、不跳子项、不扩大600s/Jobs2掩盖失败。

TTY 降级、48TiB MapFixed、实验 io_uring/nftables 保持原裁定；无72小时验证、未授权x64构建或第三方推送。完整 baseline 在整体改造完成后统一运行。
