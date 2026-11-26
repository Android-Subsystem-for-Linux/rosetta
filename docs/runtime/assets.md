# 资源目录与 guest 挂载

[文档目录](../README.md) · [rootfs](rootfs.md) · [映射文件](../ipc/mapping-files.md) · [术语表](../guide/glossary.md)

Sentry 在自己的挂载命名空间中，把 APK 的整个 `assets/uncompressed/` 只读挂到源命名空间的 `<dataDir>/assets/`。下文用 `<filesDir>` 表示 `<dataDir>/files`。容器启动时，Sentry 按源路径查找已有的 `xta64/` 目录，把它只读挂到容器的 `/mnt/xta64/`；OCI `bind` 挂载的源路径落在 `<dataDir>/assets/` 下且声明为只读时（例如容器引擎的 `docker/docker-init`），同样从源命名空间直接只读挂入容器。用户程序和依赖由调用方放入 [rootfs](rootfs.md)。

```mermaid
flowchart LR
    Static["core/src/main/assets/uncompressed/"] --> Stage["Gradle 汇集资源"]
    Generated["生成的 xta64/ 与 docker/"] --> Stage
    Stage --> APK["APK assets/uncompressed/"]
    Stage --> Embed["standalone 的 embed.FS"]
    APK --> R["Resources"]
    Embed --> R
    R --> D["Sentry 的 decorfs 挂载<br/>&lt;dataDir&gt;/assets"]
    D -->|"查找 xta64 子目录并只读挂载"| G["容器 /mnt/xta64"]
    D -->|"只读 OCI bind（如 docker/docker-init）"| B["容器目标路径"]
```

## 打包和枚举

维护的资源放在 `core/src/main/assets/uncompressed/`。Gradle 将它与生成的载荷合并到 `core/assets/files/`，供 APK 和 Go embed 使用。输入路径冲突会使构建失败。最终 APK 针对合并后的 `assets/uncompressed/` 子树逐文件使用 ZIP 的 STORED 方法，包含无扩展名的 loader 和新加入的嵌套文件。

逻辑资源名相对于 `uncompressed/`。Android 通过 `AssetManager.list` 取得子项，普通文件长度取自 `AssetManager.openFd` 返回的 `AssetFileDescriptor`。standalone 使用 `embed.FS.ReadDir` 和目录项属性。两种打包格式通过文件隐式形成目录，只含空目录的输入不会生成可挂载节点。

目录模式为 `0555`，普通文件为 `0444`，有执行位的源文件为 `0555`。构建将共享资源源树的执行位记录在挂载树外的 `uncompressed.exec.json` 中。实际目录决定成员关系。`xta64/SHA256SUMS` 是可读取的校验文件。

## Resources 接口

| 操作 | 契约 |
|---|---|
| `ReadDir(name)` | 枚举直接子项的名称、模式与长度。`.` 表示整个资源根。 |
| `Open(name)` | 返回独立读取位置的可读、可 seek 流，由调用方关闭。 |
| `ReadFile(name)` | 返回调用方拥有的字节副本，适合 XML 和小配置。 |
| `OpenFD(name)` | 交付可读、可共享映射的文件 FD。逻辑偏移从 0 开始，EOF 等于单个资源长度。调用方接管所有权。 |

产品构建用 `rosetta_mobile_assets` 明确选择 APK。Kotlin 入口把同一个宿主适配器作为进程回调和 APK 资源接口交给 Sentry。目录元数据在 Sentry 读取，代理 FD 通过本 Worker 的 `IWorkerHost.openAsset` 向 Supervisor 取得。Supervisor 重启认养后，后续请求使用新交付的 host。Android shell 下的 standalone 驱动只提供进程回调，资源与其他 Linux 测试一样来自同源 embed。普通消费者只依赖 Resources。

## FD 的取得与释放

```mermaid
sequenceDiagram
    participant S as Sentry / decorfs
    participant U as Supervisor
    participant K as Android 内核
    participant E as executor
    S->>U: 首次打开 inode，按相对路径请求代理
    opt Supervisor 首次见到该文件
        U->>K: 用 AssetFileDescriptor 注册只读代理
        K-->>U: 原始 proxy FD，保存到进程退出
    end
    U-->>S: 通过 AIDL 返回 dup，接收端 detachFd
    alt AppFuse 支持只读共享映射
        S->>E: 捐出指向同一 AppFuse inode 的 FD
        E->>K: 映射资源
        opt 页缓存未命中
            K->>U: 共享 HandlerThread 执行 onRead
            U-->>K: 从 APK 对应偏移读取
        end
    else 当前 Sentry 确认代理映射不可用
        S->>S: 关闭收到的副本，按需把文件写入 memfd
        S->>E: 捐出 memfd
    end
```

| 环境 | 首次打开一个文件时 | 后续读取和映射 |
|---|---|---|
| Android 支持 AppFuse 只读共享映射 | Supervisor 按资源路径取得共享 proxy FD，AIDL 向 Sentry 交付副本，Sentry 使用 `detachFd()` 转给 Go | decorfs 内的 inode 复用这个 FD。AppFuse 在缺页或读取需要数据时向共享 HandlerThread 发请求 |
| Android 的 AppFuse 不可用或系统策略拒绝映射 | 从原 APK assets 按偏移流式写入该文件的匿名 memfd，完成后移交原 FD | 复用该 inode 的 memfd |
| standalone | 从 embed 文件流式生成同样的 memfd | 复用该 inode 的 memfd |

memfd 的宿主打开模式由 Linux 固定为 `O_RDWR`。decorfs 只发布 guest 的只读文件和读/执行映射，私有可写映射由 gVisor 写时复制。

Sentry 在首次取得真实代理时以 `PROT_READ` 和 `MAP_SHARED` 建立一页映射并解除，按进程记住结果。此操作检查内核和当前应用 SELinux 域的实际权限。系统明确拒绝代理或映射时选择 memfd。资源读取、内存分配和 FD 配额等错误返回调用方。

Supervisor 进程按规范的相对资源路径索引已打开的代理文件。首次创建与发布在同一个 Mutex 下完成，并发请求取得同一个 AppFuse inode。每个成功创建的原始 proxy FD 一直由进程持有，容器关闭和 Service 重建均保留它。每个用过的文件占一个外层 proxy FD 和一个内层 APK FD，页缓存由 Linux 按内存压力回收。

AIDL 序列化返回值时会关闭发送方提供的 ParcelFileDescriptor。Supervisor 对缓存原件调用 `dup()` 作为返回值，Binder 为接收进程安装引用同一内核文件的 FD。各 Sentry 和 executor 的映射共享同一 inode 的页缓存，guest 的每次 open 独立维护文件偏移。[Android 的返回值所有权契约](https://developer.android.com/reference/android/os/ParcelFileDescriptor#writeToParcel(android.os.Parcel,int))

Supervisor 的资源代理和 RunscEdgeProvider 共用进程唯一的 AppFuse 回调 HandlerThread。`onGetSize` 返回 asset 长度，`onRead` 从 APK FD 的 `startOffset + offset` 读取，并以该 asset 的末尾为界。最终释放代理时，`onRelease` 关闭内层描述符。Supervisor 进程退出同时结束这些代理的服务，原容器可能在后续读取或缺页时遇到 I/O 错误。新的 Supervisor 按请求建立新的代理。

## 运行资源挂载

| 访问位置 | 可见内容 |
|---|---|
| Sentry 源命名空间的 `<dataDir>/assets/` | 挂载点由 Sentry 在命名空间内创建，宿主没有对应目录；资源字节保存在 APK 中，普通 VFS 目录操作可枚举全部已打包子项，容器装配前即可访问 |
| 容器的 `/mnt/xta64/` | 源目录 `<dataDir>/assets/xta64/` 的只读挂载，同一文件在两处的设备号和 inode 号相同 |
| 只读 OCI `bind`（源在 `<dataDir>/assets/` 下） | 从源命名空间查找该文件或目录并只读挂入容器（如容器引擎 `--init` 挂入 `/sbin/docker-init`）；未带 `ro` 选项时启动报错 |

Sentry 的源命名空间随内核创建和释放。`<dataDir>/assets` 与 `<filesDir>` 的挂载点都在这个命名空间里创建；后者以宿主数据目录里的 `files/` 为内容来源（`files/` 不存在时 Sentry 先按 `0700` 建立），前者不需要宿主目录。Sentry 在容器根文件系统中准备 `/mnt/xta64` 挂载点。OCI 挂载目标与 `/mnt/xta64` 相同，或是它的父路径或子路径时，启动会报错。没有可写层的 overlay rootfs 需要预先包含 `/mnt/xta64` 目录。只读挂载复用源目录已有的 VFS 目录项和 inode。首次打开普通文件时，decorfs 才向 Resources 取得数据 FD。executor 通过现有映射通道接收该 FD。`/var/cache/x64loader` 由 rootfs 提供。[映射文件关联](../ipc/mapping-files.md)

checkpoint 一起保存源命名空间、容器挂载和资源名。恢复后两处路径继续引用同一 inode，已打开资源的数据 FD 从同一构建的 Resources 重新取得。

以下 standalone 用例在 userdebug 设备上检查任意子目录、首次打开时取得 FD、只读属性和映射降级。

```sh
./gradlew device --args='go -serial <设备序列号> -root -run Test(ArbitraryResourceDirectory|ResourceFDMappingFallback|RuntimeResourceMounts|RuntimeResourceBind)$'
```

APK 的完整执行通过 [Box64 官方测试](../development/x64-validation.md)验证。跨容器共享可通过对照不同 Sentry 与 Supervisor 所持资源 FD 的设备号和 inode 检查。
