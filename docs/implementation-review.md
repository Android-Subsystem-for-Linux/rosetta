# 实施顺序与交付

[review](architecture-review.md) · [清理](cleanup-files.md) · [验收](acceptance.md)

**进程角色方案按已通过 review 的计划交付；完成时只保留目标模型。部署必须卸载重装，不做数据迁移。**

补充的 [Guest 身份与统一元数据计划](file-metadata-implementation.md)已采纳完整 DB 外挂目标，具体钩子与已裁定的信息边界按本轮总 review 实施。由 Sentry 树外扩展提供统一元数据，仅条件性接入 gofer VFS，LISAFS 保持上游，rootfs 直接 Gofer、删除根 overlay/上层/副本回退与旧模型；仅独立 tmpfs 保留临时语义，三层角色和 systrap 不变。

高优先级 [x64loader 资源供给](runtime-assets.md) 纳入[本轮一次性总 review](target-review.md)：统一资源抽象供给，Go mobile 的私有后端只用运行时 assets API、standalone 的私有后端用同源 embed；内存 blob/独立 guest tmpfs，装载后只读并随 Kernel 回收；取消 Prepare/Bundle、Sentry.Boot 宿主解包、system-runtime 持久目录/只读宿主 bind。此项不得作为其他重构的附带存储变更。按已通过总 review 的范围实施；完整 baseline 在整体完成后运行。

```mermaid
flowchart LR
    Review["资源方案 / 测试冲突确认"] --> Remove["移除宿主解包与目录输入"]
    Remove --> Load["assets API / 独立 guest tmpfs"]
    Load --> Seal["完整装载 / 只读发布"]
    Seal --> Test["Android assets 环境验证 / 回收"]
```

[外部 XML/配置](assets-layout.md) 同步遵守 assets API 输入规则。XML 使用唯一资源源目录的 dbus/cache-introspection.xml，删除 Go 的 IntrospectionXML 拼接；初始化层注入 Resources，服务器通过抽象读取一次并保存内存文本。APK 打包与返回签名核对使用真实 assets 环境；非 Go mobile 入口使用同源 embed，删除内联/环境变量/XML 磁盘 fallback。

| 资源实施步骤（review 后） | 验证 |
|---|---|
| 统一资源抽象与管理 | core/assets 的 Resources/ResourceManager；业务只按资源名读取，具体后端私有；验证上层无平台/后端分支 |
| 统一资源源目录与后端 | 总 review 明确目录/Gradle/gomobile/tag 的变更边界；APK assets 与 standalone embed 同源、显式选择 |
| 移除 Prepare/Bundle 与 Sentry.Boot 调用 | 无 MkdirTemp/OpenFile/Copy/Rename 载荷解包路径 |
| 移除 system-runtime 目录与只读宿主 bind | 删除解包/宿主 bind 的源码与配置；旧 APK 应用数据随卸载删除，无目录迁移或启动清理代码 |
| 独立资源 tmpfs 的装载与发布 | assets 原树只读挂到 /sys/kernel/x64loader；guest sysfs 在挂载前准备空节点；不创建宿主资源目录，不生成 ld 别名 |
| 替换 ROSETTA_X64LOADER_DIR 测试供给 | 保留 standalone 测试，用同源 go:embed；移动 assets API 另在 Android 环境验证，无 adb push/os.Open 目录 |
| 验证失败与退出 | 未完成资源不发布、句柄/缓冲释放、Kernel 退出回收；宿主 rootfs 不写入资源 |
| Box64 派生缓存 | /var/cache/x64loader 按普通 rootfs 访问；删除专用 tmpfs、隐式 mkdir/权限设置和缓存路径保留检查 |


```mermaid
flowchart LR
    R["用户 review"] --> D["独立类型 / Room 新 schema"]
    D --> M["SystemManager / SandboxManager"]
    M --> A["角色 / AIDL / probe"]
    A --> L["认养 / 退出 / stub 池与压力回收"]
    L --> N["模块与生成物整体替换"]
    N --> V["清理 / 卸载重装 / 验收"]
```

| 顺序 | 修改范围 | 阶段检查 |
|---|---|---|
| 1 | 两套 ID/封闭 Launch/角色枚举；systems/sandboxes 与四张角色表；独立 DAO | 空库创建/再次打开、FK、占组件事务、旧表不存在 |
| 2 | 两个管理器替换 WorkerBindings；Supervisor 编排容器/全局操作 | 家族互斥、并发启动/失败/取消、出生固定、死亡后复用组件 |
| 3 | Service 唯一角色；新AIDL/[参数与返回类型](aidl-types.md)/子引用；probe 使用 SandboxManager | 专用 Binder、一次 attach、JNA-only probe、合并探测/等待者取消、完成后退出 |
| 4 | 分类型重要绑定/认养/删除；空闲上限1与组件压力回收 | Supervisor 更替接续 active/idle、失去 sentry 全部回收、迟到回调与同名重建 |
| 5 | 原 systrap hosted 池与 a64shim 必要清理修正 | 原 unmap/context 时序；旧映射/JIT/返回提示不泄漏；无新共享协议 |
| 6 | processes 模块/包、Go 角色对象、app/runsc/KSP/脚本/测试与生成物 | 冷构建无旧包/接口/表；各角色实际装载库符合目标 |
| 7 | 真实 OCI、差分、FD/存储、资源/性能、失败项与全部255 | 同一安装产物 ≥229 PASS，原231逐项零回退，报告最慢case |

第1—6步只做相关编译和针对性检查；整体链路完成后统一完整baseline。交付前按删除清单清理源码/生成物与全部文档，随后卸载重装验收。

gVisor 接入保持最小；本轮新增接入按总 review 明确的范围实施，并分别提交；范围外的新增机制须报告具体依据。内核/systrap 扩展仍须先核对用户态可能性并获明确授权，不以复用名义越界。

TTY 降级不进入本轮；48TiB MapFixed 暂不支持，io_uring/nftables 保持关闭，不改测试结果掩盖限制。不做72小时验证、不构建未经授权的x64、不推送第三方分支。
