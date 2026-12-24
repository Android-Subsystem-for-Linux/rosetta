# 应用数据目录与存储布局

[文档目录](../README.md) · [总体架构](overview.md) · [decorfs](../subsystems/decorfs/overview.md) · [安全模型](security.md) · [术语表](../guide/glossary.md)

**Rosetta 在 Android `<dataDir>`（`/data/user/0/com.github.asl.rosetta`）下按单一所有权划分子目录：每个存储区只由一个组件定义格式并读写，没有跨库事务或跨版本迁移逻辑。** 升级或切换构建采用卸载重装、从空数据开始；Android 自动备份与设备迁移规则（`backup_rules.xml` / `data_extraction_rules.xml`）排除了绑定当前安装实例与硬件密钥的 `databases/`、`decorfs/`、`engine/`、`run/`、`tpm/` 与 `files/arcane-secrets.enc`，使 `files/` 仅承载 App 层配置与用户项目。

```text
<dataDir>/
├── databases/boss.db                # Boss（Kotlin / Room）：Employee 进程树与启动快照
├── code_cache/
│   ├── shim/<group>/                # executor 缓存线程（Rust）：SHC3 共享 mmap 哈希表与两代追加 Zstd 翻译缓存
│   └── inference/                   # InferenceRole：staging/<hex16>/ 外部权重暂存与 ep_context/<vendor>/<ver>/<soc>/ 编译缓存
├── cache/
│   ├── asset-fd/                    # AssetFileProvider（:boss）：AppFuse 不可用时的 APK 指纹持久化 EROFS 副本缓存
│   └── erofs-entry-fd/              # ErofsArchive（framework/foundation）：AppFuse 不可用时按归档隔离的单条目副本缓存
├── decorfs/                         # Sentry / Engine（framework/decorfs）：state 页与 buckets/000..255/ 属性表及 l2s 对象
├── engine/                          # EngineRole（Go dockerd）：daemon.json、containerd.d/、docker/ 与 run/
├── run/                             # ASL 跨角色运行时 IPC 与临时只读注入端点（不入备份）
│   ├── arcane-secrets/              # App 启动期临时只读目录（0700），健康检查就绪后立即清除
│   ├── audio/pulse/native           # AudioRole：按需共享单例 PulseAudio Unix socket（保留父目录同 inode）
│   ├── bluetooth/bt.sock            # BluetoothRole：按需共享单例 P2P D-Bus（dev.asl.Bluetooth1）端点
│   ├── codec/video                  # CodecRole：按需共享单例 P2P D-Bus（dev.asl.Codec1）端点
│   ├── camera/camera                # CameraRole：按需共享单例 P2P D-Bus（dev.asl.Camera1）端点
│   ├── display/<hex16>/             # DisplayRole：按容器派生的 gpu / kms / input 与 s/{agent,host.env}
│   ├── inference/                   # InferenceRole：按容器隔离的 <hex16>/{dbus.sock,s/grpc.sock} 与 models/<hex16>/
│   └── tpm/<hex16>/tpm              # TpmRole：按容器派生的 P2P D-Bus（dev.asl.Tpm1）端点
├── tpm/                             # TpmRole（不入备份）：AndroidKeyStore AES-256-GCM 加密的 libtpms 持久状态
│   ├── c/<hex32>/                   # 匿名按容器绑定的 vTPM 状态（docker rm 时随 KeyStore 别名销毁）
│   └── n/<hex32>/                   # 具名持久化 vTPM 状态（dev.asl.tpm.name，跨 docker rm 保留）
├── no_backup/zstd-bundles/<id>/<ver>/   # ZstdBundle SPI（如 qnn/2.53.0/）：按需从 .tar.zst 原子解压的固件/载荷、含 APK fstat 指纹的 .ready 标记与父目录 .<id>.lock 跨进程锁（天然不入云备份/迁移）
└── files/                           # App 层（Context.filesDir），ASL 运行时不触碰
    ├── arcane-secrets.enc           # App（0600，不入备份）：AndroidKeyStore AES-256-GCM 密文
    ├── projects/                    # App：bind 挂载进 rosetta-ui 的 Compose 项目目录
    ├── datastore/                   # App（Jetpack DataStore）：rosetta_prefs.preferences_pb
    └── <调用方 rootfs / checkpoints>  # 测试夹具或 runsc 用户提供的外部目录
```

| 存储区 | 保存内容 | 唯一所有者 | 引擎与并发机制 |
|---|---|---|---|
| `databases/boss.db` | `employees`、`boss_state` | `:boss`（Kotlin / Room） | `AndroidSQLiteDriver`（系统 SQLite）、WAL、`synchronous=NORMAL`、busy timeout 5 s |
| `code_cache/shim/` | `meta`、`lock` 与两代 `<代>.table`/`.data` | executor 缓存线程（Rust shim） | `SHC3` 跨进程无锁只读 `MAP_SHARED` 哈希表 + 写者目录 `flock` 追加 Zstd 压缩数据，见[持久缓存的文件](../subsystems/execution/cache-and-coherence.md#持久缓存的文件) |
| `code_cache/inference/` | `staging/<hex16>/`（外部权重模型临时私有拷贝）与 `ep_context/<vendor>/<ver>/<soc>/<xxh3>.ctx.onnx` | `InferenceRole`（Rust `repo.rs` / `ep_cache.rs`） | `staging/` 加载完毕即删；`ep_context/` 原子重命名缓存编译后 NPU 二进制图，升级时自动清旧版本目录 |
| `no_backup/zstd-bundles/<id>/<ver>/` | 从 APK/Split 固实 `.tar.zst`（如 `skel.tar.zst`）按需原子解压的 NPU/DSP 固件或只读数据载荷、含 APK `fstat` 指纹的 `AtomicFile` `.ready` 标记与父目录 `.<id>.lock` | `framework/foundation`（`ZstdBundles`） | 位于 `Context.noBackupFilesDir`，天然排除 Android 自动备份与换机迁移；业务首次激活时经 `ensureReady()` 按需解压（自动处理动态 Split 安装后 `AssetManager` 刷新、同版本覆盖安装重解与失败自愈，进程内锁 + 跨进程 `FileChannel.lock()` 防并发）；`:boss` 启动后以非阻塞 `ISOLATE` 后台任务运行 `pruneOrphans()` 按 `ZstdBundle` SPI 回收已卸载分包孤儿目录 |
| `cache/asset-fd/` | `<assetHash>/<sliceTag>/<assetHash>.asset` 降级拷贝副本（`core.erofs` / `fonts.erofs` / `features/*.erofs`） | `AssetFileProvider`（`:boss`）/ `ProxyAssetFds` | 仅在 AppFuse 不可用或拒绝只读共享映射时按各资产独立隔离作用域与 APK 切片元数据指纹经临时文件 + 原子重命名落盘复用并清理同资产旧版本目录；热装其他分包互不驱逐，AppFuse 可用时自动回收 |
| `cache/erofs-entry-fd/` | `<archiveHash>/<sliceTag>/<sha256(entry)>.asset` 降级拷贝副本（如 `fonts.erofs` 内字库条目） | `framework/foundation`（`ErofsArchive` / `ProxyAssetFds`） | 仅在 AppFuse 不可用或拒绝只读私有映射时按归档隔离落盘复用并清理同归档旧版本目录；不同归档互不驱逐，AppFuse 可用时自动回收 |
| `decorfs/` | `state` 页与 `buckets/000..255/` 下的 guest owner、xattr、l2s 计数、冷路径 DAC 撤销记录与承载对象 | `framework/decorfs`（Sentry 与 Engine 宿主 API 共用） | `AFS2`/`AFM2` 共享 `mmap` + `state` seqcount/attrEpoch + 256 桶目录 `flock` + 两级 Scrub 修复，见 [decorfs 内部实现](../subsystems/decorfs/internals.md) |
| `engine/` | `daemon.json`、`containerd.d/`、`docker/`（containerd content/snapshot）、`run/`（`docker.sock`、`docker.pid`、`resolv.conf`、`tmp/`） | `EngineRole`（dockerd + embedded containerd） | 上游 boltdb + decorfs 宿主 API 清理与解层，见[容器引擎](../subsystems/engine/overview.md#进程目录与配置) |
| `run/audio/pulse/` | 全局 PulseAudio 端点 `native` | `AudioRole` | 按需共享单例监听，永久保留目录 inode、重启仅重建 socket，见[音频子系统](../subsystems/media/audio.md) |
| `run/bluetooth/` | 全局蓝牙 P2P D-Bus 端点 `bt.sock` | `BluetoothRole` | 按需共享单例监听，多容器复用同一 UDS，见[虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| `run/codec/` | 全局视频编解码 P2P D-Bus 端点 `video` | `CodecRole` | 按需 60 s 空闲退出单例，`/dev/video32`（硬解）与 `/dev/video33`（硬编）共用，见[硬件视频编解码](../subsystems/media/codec.md) |
| `run/camera/` | 全局摄像头采集 P2P D-Bus 端点 `camera` | `CameraRole` | 按需 60 s 空闲退出单例，`/dev/video0..N` 共用，见[摄像头子系统](../subsystems/media/camera.md) |
| `run/display/<hex16>/` | 单容器 `gpu`、`kms`、`input` 套接字及 `s/{agent,host.env}`（`s/` 只读 bind 至 `/mnt/asl/run/display`） | `EngineRole` 创建目录、`DisplayRole` 监听与写宿主时区 | `SHA-256(containerId)` 前 16 位避免 108 B `sun_path` 溢出，容器任务结束时移除 |
| `run/inference/{<hex16>,models/<hex16>}/` | 单容器宿主侧 `dbus.sock`、只读 bind 至 `/mnt/asl/run/inference` 的 `s/grpc.sock` 及可写 bind 至 `/mnt/inference/models` 的模型仓 | `EngineRole` 创建目录、`InferenceRole` 监听与读模型 | `docker stop` 移除 `<hex16>/` 并保留 `models/<hex16>/`；`docker rm` 清理两者，见[宿主加速推理](../subsystems/inference/overview.md) |
| `run/tpm/<hex16>/` | 单容器 `tpm` P2P D-Bus 套接字 | `EngineRole` 创建目录、`TpmRole` 监听 | `SHA-256(containerId)` 前 16 位，任务删除时移除（不触碰持久状态） |
| `tpm/{c,n}/<hex32>/` | AndroidKeyStore AES-256-GCM 加密的 `libtpms` `permall` / `volatilestate` / `savestate` 密文 | `TpmRole`（`EncryptedTpmStateStore`） | 同目录原子写回；匿名容器槽（`c/`）随 `docker rm` 删除，具名槽（`n/`）持久保留，见[虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `files/arcane-secrets.enc` & `run/arcane-secrets/` & `files/projects/` | AndroidKeyStore 加密的 `rosetta-ui` 凭据（`0600`）、启动期临时 `_FILE` 只读注入目录与 Compose 项目文件 | App 主进程（`ArcaneCredentials` / `ArcaneBootstrap`） | 凭据经 `KeyStoreEnvelope` 静态加密；启动 `rosetta-ui` 时短时挂载至 `/run/secrets:ro`，`/api/health` 通过后立即销毁临时文件 |
| `files/datastore/` | `rosetta_prefs.preferences_pb`（`AppPreferences` 与 `DisplayPreferences`） | App 主进程（Jetpack DataStore） | Preferences DataStore 原子写回 |

---

## `boss.db`：事务与 Employee 出生记录

```mermaid
flowchart TB
    R["挂起短事务：预留 Employee 与组件槽并提交"] --> B["事务外：执行 AMS 绑定、Binder 连接与初始化"]
    B -->|"成功"| U["短事务：条件更新为 READY"]
    B -->|"失败或取消"| D["停止原实例并等待 Binder 死亡确认"]
    D --> F["短事务：释放组件槽占用"]
```

Employee 的启动记录与它的父进程、名字在同一挂起短事务中提交。事务不包住 Binder、文件 I/O、角色回调或死亡等待，也不反向获取管理器锁。高频 executor 借出与归还只改 Sentry 内存，不写 Room。

| 字段 | 契约 |
|---|---|
| `EmployeeId`、`role_key` | 标识实例及角色；角色名来自 `RoleFactory` 注册，不使用中央角色枚举 |
| `arguments_json` | `RoleFactory` 提供 `KSerializer`，用 `kotlinx.serialization` 保存不可变启动参数；Sentry 参数含 OCI 原文与 runsc `bundlePath`，供 [`state` 快照](../subsystems/devtools/overview.md#state)使用 |
| `parent`、`name` | 创建者 `EmployeeId`（顶层为空）；全表唯一的 Employee 名字（顶层与具名子 Employee 共用），见[进程树](../subsystems/process/architecture.md#进程树) |
| `component` | 512 槽位统一唯一约束；原实例 Binder 确认死亡后才释放槽位 |
| `state`、`instance_token`、`pid`/`uid` | 生命周期状态与诊断身份，不能代替原 Binder 的死亡确认 |
| `exit_code` | Employee 经 `EmployeeHost.exited` 报告的退出码；命名非常驻顶层 Employee 死亡后与 `DEAD` 记录一并保留 |
| `boss_state.boot_count` | 限定同一次设备启动内的认养恢复，设备重启后在同一事务中清空 `employees` 表，见[设备重启](../subsystems/process/lifecycle.md#错误engine-重启与设备重启) |

FD、Binder、地址窗口和原生指针均不进入快照；Parcelable 仅用于 IPC。

## `code_cache/shim`：翻译缓存

所有 executor 共享同一目录，由 Rust 直接读写并按编译条件与来源内容复用（不按容器分区）。放在 Android `Context.codeCacheDir` 下，系统在 App 升级时自动清空，与编译器指纹随版本变化的契约天然一致，详见[持久缓存的文件](../subsystems/execution/cache-and-coherence.md#持久缓存的文件)。

## 删除、退出与崩溃行为

| 事件 | 处理 |
|---|---|
| 停止 / 删除容器 | 任务结束（`docker stop`）停止 Sentry、executor、`display:<id>` 与 `tpm:<id>`，删除管理记录及 `run/{display,tpm}/<hex16>/`；永久删除容器（`docker rm`）额外经 Engine `destroy` 事件清理匿名 `tpm/c/<hex32>/` 与对应 AndroidKeyStore 别名，保留具名 `tpm/n/<hex32>/` 以及共享的 `decorfs/` 与 `code_cache/shim/` |
| 删除文件名字 | 属性仍跟随真实 inode，已有 FD、映射或其他硬链接继续使用；确认新 inode 复用同 ID 时 decorfs 自动重置旧槽，见 [inode 生命周期与 Scrub 回收](../subsystems/decorfs/overview.md#inode-生命周期与-scrub-回收) |
| executor 退出 | 已追加的完整翻译包保留供其他实例复用，写到一半的包只占空间、不被索引 |
| 进程崩溃或掉电 | `boss.db` 按 SQLite WAL 恢复；`code_cache/shim/` 不 fsync，丢失尾部按未命中处理；decorfs 在打开时以微秒级 `Quick Scrub` 清理残留 `l2sConverting`/奇数 `lease`/`m.new`/`dac`，并在崩溃恢复后或每 24 小时执行全量 `Host.Scrub`，掉电不保证跨属性表与宿主目录原子落盘，见[最终一致性与 Scrub 修复](../subsystems/decorfs/internals.md#最终一致性与-scrub-修复) |
