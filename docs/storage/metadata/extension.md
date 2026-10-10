# Sentry 树外扩展与 VFS 钩子

[文档目录](../../README.md)

**扩展位于 Sentry；LISAFS 保持上游。gVisor 树内只暴露可选接口与生命周期钩子，不包含 DB、SQL、属性存储或另一套权限算法。**

```mermaid
flowchart LR
    Mount["InternalFilesystemOptions<br/>可选 GuestMetadata"] --> Bind["宿主 inode 导入钩子"]
    Bind --> Handle["本 inode 的扩展句柄"]
    Handle --> View["内存权限快照"]
    Handle --> Change["元数据操作"]
    View --> Algo["原 VFS / ACL / capability helper"]
    Change --> Core["core MetadataStore"]
    Core --> DB[("共享 DB")]
    Data["大小 / 时间 / 数据 / 目录操作"] --> Original["原 Gofer 客户端与 LISAFS"]
```

| 树外接口职责 | 参数与结果 |
|---|---|
| Bind | 容器内固定作用域、原消息提供的真实 dev/ino、宿主初始属性与文件引用 → inode 句柄或明确错误 |
| View | 返回不可变 guest owner/mode/ACL/特权状态；仅内存读取，不做 SQL/RPC |
| Apply | 已用原 helper 校验的变更、revision → 单事务提交并发布所有别名的新快照 |
| Xattr | Get/Set/List/Remove、ACL、capability 均在 Sentry 内处理；原 size/flags/namespace 规则 |
| Create | 原 guest 创建者、mode/default ACL/SGID → 宿主创建参数与待登记的 guest 属性 |
| Retire / Release | 删除最后 link、rename 覆盖、活 FD 与 inode 引用 → 退役或释放状态 |

接口类型放在 gofer 客户端的扩展接缝中；core 实现它们。不向 pkg/lisafs 添加自定义元数据类型。扩展由 Runtime 构建挂载时注入，活挂载不切换后端；每个 Sentry 对所有宿主挂载共享一个 Store。

```mermaid
flowchart TB
    Op["元数据边界"] --> Present{"扩展存在？"}
    Present -->|否| Base["原上游函数体 / errno / 锁时序"]
    Present -->|是| Hook["调用扩展"]
    Hook --> OK["扩展结果"]
    Hook --> Error["原样返回扩展错误"]
```

| 必要接入点 | 有扩展时 | 无扩展时 |
|---|---|---|
| inode 导入 / 宿主 stat 重验证 | 分开保存真实属性与 guest 快照，合并对 guest 的属性结果 | 原缓存初始化与重验证 |
| 权限 / sticky / ACL / setattr 校验 | 将扩展快照交给原 helper；不更改 auth/VFS 算法 | 原属性与原 ACL 行为 |
| 元数据读写 / xattr | 树外后端处理；混合 SetStat 的 size/time 仍走原文件操作 | 原消息与宿主行为 |
| create / mkdir / symlink / bind socket | 使用真实宿主身份和基础 mode；原回复成功后登记 guest 属性 | 原创建参数与行为 |
| 宿主 UDS connect | 原 guest 权限校验后，使用既有 HostOwner 向 ConnectWithCreds 提供真实宿主 UID/GID；不在 Gofer 切换成虚拟身份 | 原凭据与原 Connect 路径 |
| 写入 / truncate / chown 的特权清除 | 仅存在特权属性时，原规则计算后原子更新 DB | 原上游路径 |
| link / unlink / rename / inode 释放 | 调用生命周期钩子；真实操作仍由原 Gofer 完成 | 原生命周期 |

钩子只能设在这些边界。不得批量替换 mode/uid/gid 访问器、改写公共 helper、复制一套 VFS，或把 SQLite 分支散落进原算法。默认函数体保留；新增分支、状态字段及生成物的具体位置见 gVisor 补丁 `gofer: add an optional guest metadata provider`。

虚拟 chmod/chown/xattr 不发到 Gofer。真实创建仍使用原消息，UID/GID 字段承载固定的真实宿主身份；guest 身份仅保存于本地 DB。ConnectWithCreds 等已有宿主接口同样保持真实身份语义。

64KiB xattr/ACL 经 guest ABI 与 Sentry 本地后端传递，不经过 LISAFS SizedString；不增加消息或改变长度编码。D-Bus 仍只负责既定的 DBT 缓存接口，不新增文件元数据服务。

宿主身份以原 FD 相关消息或已捐赠 FD 为依据，不以路径作为 DB 主键。inode生命周期对齐Samba/fakeroot机制；外部绕行变化不另加完整识别。宿主管理信息来源仍须准确：原 StatFS 消息不含 mount flags，原 Open 不保证给每种节点捐赠 FD，不能在接口草图里假装信息齐全。已裁定仅使用真实 owner、OCI readonly 与原 Statx 已报告的限制，不保证识别所有宿主只读 bind/SELinux 限制；实际 I/O 保留宿主错误，不扩展协议或强制捐赠 FD。

预期树内范围仅 pkg/sentry/fsimpl/gofer 的扩展接缝与必要生成物。pkg/lisafs 和 runsc/fsgofer 不承载这套新后端；旧的 Gofer XattrProvider 接入已删除。

每个钩子的变更说明列出原函数、插入位置、必要性、锁/引用、nil 默认路径与 error 语义；无扩展时与原上游结果、errno、目录操作、FD 和锁行为对照。专项检查见[元数据验收](../../development/validation.md#定点验证清单)。
