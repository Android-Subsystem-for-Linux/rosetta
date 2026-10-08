# 目标方案 · 本轮一次性总 review

**已批准：[缓存配置独立拉取与反向推送](cache-configuration-review.md)。两个普通 D-Bus RPC；首次由 a64shim 调用 Ledger 获取完整账本，后续由 Sentry 调用 a64shim 的 CacheUpdated 只发增量；内容加载/保存使用 Load/Store，与配置解耦。同步流程见专题；每个方法的参数、完整类型与返回值分别列在[接口文档](cache-dbus-protocol.md)。反向 CacheUpdated 与 Tgkill、DeliverMappingFd 统一为[同一个 ExecutorControl 对象和接口](executor-control.md)。**

**本稿汇总已通过总 review 的实施范围。专题文档解释细节；三层角色、上游协议、不落盘与卸载重装按已裁定方案实施。完整 baseline 在整体改造完成后统一运行。**

```mermaid
flowchart TB
    Sup["Supervisor / Kotlin / Room"] --> Sys["System：固定 sentry / gofer"]
    Sup --> Box["Sandbox：固定 executor / 一次性 probe"]
    Sys --> S["Sentry / 原 gVisor Kernel"]
    Sys --> G["Gofer / 原文件服务"]
    S <-->|"上游 LISAFS"| G
    G --> Host["原宿主 rootfs / bind，无 COW"]
    S --> Meta["可选树外文件元数据扩展"]
    Meta --> DB[("同一 rosetta.db<br/>file_inodes + file_xattrs")]
    S --> R["统一 Resources / ResourceManager"]
    R --> Mobile["产品：assets API"]
    R --> Embed["standalone：同源 go:embed"]
    R --> XML["Cache Server 内存 XML"]
    R --> Mem["独立 guest 资源 tmpfs<br/>完整装载后只读"]
    S <-->|"原 systrap / native D-Bus"| Box
```

| 编号 | 本次审阅的具体方案 | 细节 |
|---|---|---|
| A | Sentry 唯一维护本容器的虚拟文件元数据；直接访问 DB；Gofer 不带 DB/CID 引导，不提供元数据 RPC | [行为](file-metadata-design.md) |
| B | file_inodes 每 inode 一行，存初始域 UID/GID、mode、ACL、ctime/revision；file_xattrs 每命名属性一行，外键关联；原子提交并发布别名快照 | [schema](file-metadata-storage.md) |
| C | 原 VFS/auth/ACL/capability helper 继续判定；扩展缺席执行原逻辑；扩展报错返回错误；仅宿主 inode 入 DB | [扩展](file-metadata-extension.md) |
| D | 创建请求的原 UID/GID 字段使用固定真实宿主身份，普通文件0600/目录0700；guest owner/mode/继承 ACL 本地登记，失败清理 FD/新节点 | [生命周期](file-metadata-lifecycle.md) |
| E | Resources.Open/ReadFile 唯一业务入口；ResourceManager 隐藏后端；流独立位置/关闭，ReadFile 返回字节副本 | [资源抽象](assets-layout.md) |
| F | 单一源目录 core/assets/files/{dbus,x64loader}；Go 实现放 core/assets；Gradle assets 指向 files；gomobile 产品用明确 rosetta_mobile_assets 标签，standalone 编译同源 embed | [打包](assets-layout.md) |
| G | 移除内联 IntrospectionXML，XML 迁入资源源目录；服务器通过 Resources 读取一次，返回内存文本；删除 docs 中手工维护的第二份 | [D-Bus](cache-dbus-protocol.md) |
| H | 删除 Prepare/Bundle、Sentry.Boot 宿主解包、system-runtime 目录/bind；ResourceLoader 只向独立 guest tmpfs 装载；封只读后挂载既定资源路径，退出释放 | [资源供给](runtime-assets.md) |
| I | 删除 ROSETTA_X64LOADER_DIR/os.Open/adb push 载荷入口；保留 shell 测试，由同源 embed 供给；APK assets API 单独在 Android 环境验证 | [测试](assets-layout.md) |
| J | 删除旧 Worker/元数据 store/协议原型/生成残留；部署直接卸载重装；不写旧目录迁移、扫描或启动清理 | [完整清单](cleanup-files.md) |

A—J 是同一实施范围。MemoryFile 后端降级不在本次评估；TTY 降级、48TiB MapFixed、实验 io_uring/nftables 与未授权 x64 工作量继续保留既定裁定。

```mermaid
flowchart LR
    Op["原元数据边界"] --> Present{"扩展存在？"}
    Present -->|否| Original["保留原函数体 / 锁 / errno"]
    Present -->|是| Adapter["小范围接入钩子"]
    Adapter --> Core["core 树外实现"]
    Core --> Err["明确结果或错误"]
```

| 允许审阅的树内接入范围 | 方法/位置 | 目的 |
|---|---|---|
| gofer.go 的可选挂载字段、inode 句柄 | InternalFilesystemOptions、inode 初始化/属性输出与权限入口 | 注入后端；真实属性与 guest 快照分开；原 helper 使用 guest 视图 |
| lisafs_inode.go 的客户端边界 | newLisafsDentry、属性重验证、create/mkdir/symlink/bind socket | 使用原回复真实身份；仅有扩展时转换创建参数，登记 guest 属性 |
| inode_impl.go 的操作分派 | setattr/chmod/xattr 分派 | 虚拟元数据本地处理；size/time 原消息处理，保留部分成功语义 |
| filesystem.go 的 ACL 与生命周期边界 | Get/SetPosixACLAt、link/unlink/rename | 原 ACL 算法接入、共享父节点协调、最后 link/覆盖退役 |
| regular_file.go / special_file.go 与必要写入/truncate 边界 | 已有特权清除位置 | 仅存在特权属性时，原规则清除虚拟 mode/capability |
| 状态生成物 | 上述新增状态字段 | 原生成流程更新，协议生成物不改 |

不批量换 mode/uid/gid 访问器，不复制 VFS 算法，不加 SQLite 分支到 auth/通用 VFS。pkg/lisafs 的 MID、布局、编解码、协商必须与所选上游一致。runsc/fsgofer 只清掉旧 XattrProvider 接入，不引入另一套 DB 后端。

## 同一 review 内需明确的技术边界

| 编号 | 已核实事实 / 问题 | 提议 / 必须明确的边界 |
|---|---|---|
| K：资源后端依赖 | 已裁定：Go mobile 的已有 API 沿用上游，AndroidGoLab/ndk 作为未覆盖 NDK API 的补充 | mobile 私有后端可使用现有 x/mobile/asset；不手写 JNI/cgo，不 fork；业务只访问 Resources |
| L：systrap 生成执行代码 | 已裁定：保留上游形态 | SighandlerBlob、导出偏移、生成/安装方式保持原样；不纳入 XML/载荷资源管理改造 |
| M：宿主挂载点 | 已裁定：允许必要的宿主操作；禁止把 assets 内容复制成宿主资源文件 | 复用原挂载点/创建行为，保留真实宿主错误；撤销 SyntheticMountpointsOnly 专用接缝提议，不因本约束增加树内扩展。资源内容仍只进入独立 guest tmpfs，无根 COW |
| N1：宿主操作限制 | 已裁定：保留原协议，按真实 owner、OCI readonly 与原 Statx 已报告的限制约束虚拟修改 | 不保证识别所有宿主只读 bind、SELinux 或未报告的限制；实际数据操作仍保留宿主结果/errno，不增补元数据 RPC或强制 FD 捐赠 |
| N2：文件删除重建 | 已裁定：对齐 Samba/fakeroot 的外挂元数据水平，不追求超过它们的外部变化识别 | container/dev/ino 关联；确认创建时重置旧记录，hardlink 共享，最后 unlink/目录删除/rename覆盖时正确退役；外部绕过 Gofer 的删除重建保留同类限制，不增加通用代际验证 |

N2 采用 [Samba/fakeroot 已核实的生命周期机制](file-metadata-source-study.md)。确认新建必须来自实际创建成功（例如 O_CREAT|O_EXCL 或 mkdir 成功），不能因为一次 open 带 O_CREAT 就清已有文件的元数据。实际 unlink/rename 失败不清记录；有其他 hardlink 不清共享记录；退役后已打开 FD 保留原内存状态，不重新插入 DB。

宿主直接绕过 Gofer 删除重建、或容器停止期间在外部替换文件，不承诺完整识别与自动纠正；包括 inode 号复用时旧记录可能残留的同类限制。该边界是用户明确接受的对标范围，不把它继续当作要求超越主流实现的阻塞项。

不为 N2 引入 generation/btime 校验框架、宿主 xattr 标记、内核通知、持续轮询、逐数据 I/O 查询、新协议或 Pseudo 式进程 abort。保留实际文件 FD/现有消息的原身份与生命周期，不取消已有正常检查。

```mermaid
flowchart LR
    Create["确认实际新建"] --> Reset["重置该 dev/ino 的旧记录"]
    Link["其他 hardlink"] --> Shared["保留同 inode 记录"]
    Delete["最后 unlink / 目录删除 / rename覆盖成功"] --> Retire["退役 DB row"]
    Retire --> FD["已打开 FD 保留内存状态"]
    External["宿主绕行删除重建"] --> Limit["保留 Samba/fakeroot 同类限制"]
```

## 设备重启的生命周期边界

设备重启后，原进程全部死亡，旧记录不能继续等待 Binder。Kotlin Supervisor 保存系统 BOOT_COUNT，变化时在 Room 事务中退役旧 System/Sandbox 记录并将容器置为 stopped；保留宿主文件元数据与缓存。同一次设备启动内保留原认养流程。见[设备重启边界](process-lifecycle.md#设备重启边界)。不以超时当作死亡，不改变角色或 Sandbox 能力。

## 普通文件异常残留（已批准）

[专项方案](memory-file-cleanup-review.md)：优先 O_TMPFILE；不支持时同一 flock 保护命名创建、unlink与专用残留清理。仅限 MemoryFile/probe 临时文件；不改变其他内存架构，不做旧 assets 目录清理。回收以最后 FD/映射释放为准。

Box64 派生缓存 /var/cache/x64loader 使用普通 rootfs 路径，不挂专用 tmpfs，不特殊创建、设置权限或处理只读根；不纳入静态 assets 的资源挂载。

静态 assets 整棵树统一只读挂载到 /sys/kernel/x64loader，保持 assets 原目录与文件名。先在本容器未挂载的 guest sysfs 内准备资源节点，再挂载 sysfs 与资源，完成后启动 guest。删除分散挂载点和 ld 别名；ELF/binfmt/库搜索路径同步使用真实资源路径。

## 统一实施与验收范围

资源挂载点准备使用本容器 guest sysfs，不再在共享宿主 rootfs 创建资源目录；不全局切换 Gofer 缓存策略。

```mermaid
flowchart LR
    Review["本次总 review / K-L-M-N边界已裁定"] --> Assets["资源抽象 / 单一文件源 / 私有后端"]
    Assets --> Mem["资源 tmpfs / 只读发布 / 挂载点"]
    Mem --> Meta["Sentry 树外元数据 / 条件性钩子"]
    Meta --> Clean["源码与生成物彻底清理"]
    Clean --> Check["arm64 定点 / qualityCheck / 性能"]
    Check --> Install["卸载重装 / 同一产物"]
    Install --> Baseline["全部失败项 + 完整255"]
```

验收保持至少229/255、历史通过项同输入逐项零回退。分别验证无扩展原行为、有扩展语义、64KiB xattr、同 inode 别名、DB 锁忙与失败、目录/文件创建回滚、最后 unlink 的打开 FD、真实资源只读/回收、APK 与 embed 后端一致性、普通 I/O 无新增 SQL/RPC。完整执行 ./gradlew qualityCheck --warning-mode fail；不加时间或跳子项掩盖问题，不做72小时，不推送第三方分支。
