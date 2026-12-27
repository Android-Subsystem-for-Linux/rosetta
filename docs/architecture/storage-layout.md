# 应用数据目录与存储布局

[文档目录](../README.md) · [总体架构](overview.md) · [decorfs](../subsystems/decorfs/overview.md) · [安全模型](security.md) · [术语表](../guide/glossary.md)

**Rosetta 在 Android `<dataDir>`（`/data/user/0/com.github.asl.rosetta`）下按单一所有权划分子目录：每个存储区仅由一个组件定义格式并读写，无跨库事务或跨版本迁移。** 升级采用卸载重装、从空数据开始。Android 自动备份与换机迁移规则排除了绑定本机实例与硬件密钥的 `databases/`、`decorfs/`、`engine/`、`run/`、`tpm/`、`files/webui/` 与 `files/webui-secrets.enc`，使 `files/` 仅承载 App 配置与用户项目。

```text
<dataDir>/
├── databases/supervisor.db          # Supervisor（Kotlin / Room）：Employee 进程树与启动快照
├── code_cache/
│   ├── shim/<group>/                # executor 缓存线程（Rust）：SHC3 共享 mmap 哈希表与追加 Zstd 翻译缓存
│   └── inference/                   # InferenceService：staging/<hex16>/ 外部权重暂存与 ep_context/ 编译缓存
├── cache/
│   ├── asset-fd/                    # SentryService（ProxyAssetFds）：AppFuse 不可用时的 EROFS 副本缓存
│   └── erofs-entry-fd/              # ErofsArchive：AppFuse 不可用时的 EROFS 单条目副本缓存
├── decorfs/                         # Sentry / Engine（framework/decorfs）：state 页与 buckets/000..255/
├── engine/                          # EngineService（Go dockerd）：daemon.json、containerd.d/、docker/ 与 run/
│   └── run/ca-certificates.crt      # EngineService 启动期 CA 束快照（0600，供 dockerd 拉取镜像验签）
├── run/                             # ASL 跨服务运行时 IPC 端点（不入备份）
│   ├── audio/pulse/native           # AudioService：按需共享单例 PulseAudio Unix socket（保留父目录 inode）
│   ├── bluetooth/bt.sock            # BluetoothService：按需共享单例 P2P D-Bus（dev.asl.Bluetooth1）端点
│   ├── codec/video                  # CodecService：按需共享单例 P2P D-Bus（dev.asl.Codec1）端点
│   ├── camera/camera                # CameraService：按需共享单例 P2P D-Bus（dev.asl.Camera1）端点
│   ├── graphics/<hex16>/            # GraphicsService：按容器派生的 gpu / kms / input 与 s/{agent,host.env}
│   ├── inference/                   # InferenceService：按容器隔离的 <hex16>/{dbus.sock,s/grpc.sock} 与 models/<hex16>/
│   └── tpm/<hex16>/tpm              # TpmService：按容器派生的 P2P D-Bus（dev.asl.Tpm1）端点
├── tpm/                             # TpmService（不入备份）：AndroidKeyStore AES-256-GCM 加密的 libtpms 持久状态
│   ├── c/<hex32>/                   # 匿名按容器绑定的 vTPM 状态（docker rm 时随 KeyStore 别名销毁）
│   └── n/<hex32>/                   # 具名持久化 vTPM 状态（dev.asl.tpm.name，跨 docker rm 保留）
├── no_backup/
│   ├── employee-slots/<slotIndex>   # EmployeeSlotHandoff：:supervisor 原子写入、:employeeN 实例化单次读取的出生交接 JSON（不入云备份）
│   └── zstd-bundles/<id>/<ver>/     # ZstdBundles：按需解压的固件载荷、.ready 标记与 .<id>.lock（不入云备份）
└── files/                           # App 层（Context.filesDir），ASL 运行时不触碰
    ├── webui-secrets.enc            # :webui（0600，不入备份）：AndroidKeyStore AES-256-GCM 密文
    ├── webui/                       # :webui（不入备份）：webui.db、webui.francis.db、tmp/、home/、docker/、run/ca-certificates.crt 与 .pending-restore/
    ├── projects/                    # App：宿主原生 WebUI 直接以 TypeBind 挂载进 Compose 容器的项目目录
    ├── datastore/                   # App（Jetpack DataStore）：rosetta_prefs.preferences_pb
    └── <调用方 rootfs / checkpoints>  # 测试夹具或 runsc 用户提供的外部目录
```

| 存储区 | 保存内容 | 唯一所有者 | 引擎与并发机制 |
|---|---|---|---|
| `databases/supervisor.db` | `employees`、`supervisor_state` | `:supervisor`（Kotlin / Room 2.8.5） | `BundledSQLiteDriver()`（共享 `libsqliteJni.so`，SQLite 3.50.1）、WAL、`synchronous=NORMAL`、busy timeout 5 s |
| `code_cache/shim/` | `meta`、`lock` 与两代 `<代>.table`/`.data` | executor 缓存线程（Rust `shim`） | `SHC3` 跨进程无锁 `MAP_SHARED` 哈希表 + 目录 `flock` 追加 Zstd 包，见[持久缓存的文件](../subsystems/execution/cache-and-coherence.md#持久缓存的文件) |
| `code_cache/inference/` | `staging/<hex16>/` 与 `ep_context/<vendor>/<ver>/<soc>/` | `InferenceService`（Rust） | `staging/` 加载完毕即删；`ep_context/` 原子重命名缓存编译图，按版本目录自动清理过期缓存 |
| `no_backup/employee-slots/` | `<slotIndex>` 出生交接 JSON（`employeeId`、`type`、`argumentsJson`） | `framework/process/runtime`（`EmployeeSlotHandoff`） | 位于 `noBackupFilesDir` 不入云备份；`:supervisor` 持槽位期间原子 `rename` 写入，`:employeeN` 实例化单次读取，死亡先验 ID 删除，`recover()` 清扫孤儿 |
| `no_backup/zstd-bundles/<id>/<ver>/` | 按需从 `.tar.zst` 解压的固件载荷、含 APK 指纹的 `.ready` 标记与父目录锁 | `framework/foundation`（`ZstdBundles`） | 位于 `noBackupFilesDir` 不入云备份；首次激活以进程内锁 + 文件锁原子解压并感知覆盖安装，`:supervisor` 后台回收已卸载分包孤儿 |
| `cache/asset-fd/` | `<assetHash>/<sliceTag>/<assetHash>.asset` EROFS 副本 | `SentryService` / `ProxyAssetFds` | 仅在 AppFuse 不可用时按资产作用域原子落盘复用并清旧；AppFuse 可用时自动回收 |
| `cache/erofs-entry-fd/` | `<archiveHash>/<sliceTag>/<sha256>.asset` 条目副本 | `framework/foundation`（`ErofsArchive`） | 仅在 AppFuse 不可用时按归档作用域原子落盘复用并清旧；AppFuse 可用时自动回收 |
| `decorfs/` | `state` 页与 `buckets/000..255/` 属性表及 `l2s` 对象 | `framework/decorfs`（Sentry / Engine 共用） | `AFS2`/`AFM2` 共享 `mmap` + `attrEpoch` + 256 桶 `flock` + 两级 Scrub，见 [decorfs 内部实现](../subsystems/decorfs/internals.md) |
| `engine/` | `daemon.json`、`containerd.d/`、`docker/` 与 `run/`（含 `0600` `ca-certificates.crt`） | `EngineService`（`dockerd` + containerd） | 上游 boltdb + decorfs 解层清理；`engine/run/ca-certificates.crt` 在启动期原子写入一次 `AndroidCAStore` 快照，见[容器引擎](../subsystems/engine/overview.md#进程目录与配置) |
| `run/audio/pulse/` | 全局 PulseAudio 端点 `native` | `AudioService` | 按需共享单例监听，保留目录 inode、重启仅重建 socket，见[音频子系统](../subsystems/media/audio.md) |
| `run/bluetooth/` | 全局蓝牙 P2P D-Bus 端点 `bt.sock` | `BluetoothService` | 按需共享单例监听，多容器复用同一 UDS，见[虚拟蓝牙](../subsystems/devices/bluetooth.md) |
| `run/codec/` | 全局视频编解码 P2P D-Bus 端点 `video` | `CodecService` | 按需 60 s 空闲退出单例，`/dev/video32` 与 `/dev/video33` 共用，见[硬件编解码](../subsystems/media/codec.md) |
| `run/camera/` | 全局摄像头 P2P D-Bus 端点 `camera` | `CameraService` | 按需 60 s 空闲退出单例，`/dev/video0..N` 共用，见[摄像头](../subsystems/media/camera.md) |
| `run/graphics/<hex16>/` | 单容器 `gpu`/`kms`/`input` 套接字与只读 `s/{agent,host.env}` | `EngineService` 建目录、`GraphicsService` 监听 | `SHA-256(containerId)` 前 16 位防 `sun_path` 溢出，容器停止时移除 |
| `run/inference/{<hex16>,models/<hex16>}/` | 单容器 `dbus.sock`、只读 `s/grpc.sock` 与可写模型仓 `models/<hex16>/` | `EngineService` 建目录、`InferenceService` 监听 | `docker stop` 移除 `<hex16>/` 保留 `models/<hex16>/`；`docker rm` 清理两者，见[宿主加速推理](../subsystems/inference/overview.md) |
| `run/tpm/<hex16>/` | 单容器 `tpm` P2P D-Bus 套接字 | `EngineService` 建目录、`TpmService` 监听 | `SHA-256(containerId)` 前 16 位，容器停止时移除（不触碰持久状态） |
| `tpm/{c,n}/<hex32>/` | AndroidKeyStore AES-256-GCM 加密的 `libtpms` 状态密文 | `TpmService`（`EncryptedTpmStateStore`） | 同目录原子写回；匿名槽 `c/` 随 `docker rm` 销毁，具名槽 `n/` 持久保留，见[虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `files/webui-secrets.enc`、`files/webui/` & `files/projects/` | 加密的 WebUI 凭据（`0600`）、本地 SQLite（`webui.db` / `webui.francis.db`）/运行时目录与 Compose 项目 | `:webui`（凭据与数据库） / App 主进程（项目目录） | `mattn/go-sqlite3` 动态链接共享 `libsqliteJni.so`（SQLite 3.50.1，WAL）；`KeyStoreEnvelope` 静态加密、零明文临时文件、排除云备份；支持 `.pending-restore/` 启动前原生两阶段恢复 |
| `files/datastore/` | `rosetta_prefs.preferences_pb`（界面与显示偏好） | App 主进程（Jetpack DataStore） | Preferences DataStore 原子写回 |

---

## `supervisor.db`：事务与 Employee 出生记录

```mermaid
flowchart TB
    R["挂起短事务：预留 Employee 与组件槽并提交"] --> B["事务外：执行 AMS 绑定、Binder 连接与初始化"]
    B -->|"成功"| U["短事务：条件更新为 READY"]
    B -->|"失败或取消"| D["停止原实例并等待 Binder 死亡确认"]
    D --> F["短事务：释放组件槽占用"]
```

Employee 的启动记录与父进程、名字在同一挂起短事务中提交。事务不包住 Binder、文件 I/O、角色回调或死亡等待，也不反向获取管理器锁。高频 executor 借出与归还只改 Sentry 内存，不写 Room。

| 字段 | 契约 |
|---|---|
| `employee_id`、`employee_type` | 标识实例及服务类型；类型来自 `EmployeeFactory` 注册，不使用中央类型枚举 |
| `arguments_json` | 由 `EmployeeFactory` 的 `KSerializer` 保存不可变启动参数；Sentry 参数含 OCI 原文与 `bundlePath`，供 [`state` 快照](../subsystems/devtools/overview.md#state)使用 |
| `parent`、`name` | 创建者 `employee_id`（顶层为空）；全表唯一的 Employee 名字（顶层与具名子 Employee 共用），见[进程树](../subsystems/process/architecture.md#进程树) |
| `component` | 512 槽位统一唯一约束；原实例 Binder 确认死亡后才释放槽位 |
| `state`、`instance_token`、`pid`/`uid` | 生命周期状态与诊断身份，不能代替原 Binder 的死亡确认 |
| `exit_code` | Employee 经 `EmployeeHost.exited` 报告的退出码；命名非常驻顶层 Employee 死亡后与 `DEAD` 记录一并保留 |
| `supervisor_state.boot_count` | 限定同一次设备启动内的认养恢复，设备重启后在同一事务中清空 `employees` 表，见[设备重启](../subsystems/process/lifecycle.md#错误engine-重启与设备重启) |

FD、Binder、地址窗口和原生指针均不进入快照；Parcelable 仅用于 IPC。

## `code_cache/shim`：翻译缓存

所有 executor 共享同一目录，由 Rust 直接读写并按编译条件与来源内容复用（不按容器分区）。放在 Android `Context.codeCacheDir` 下，系统在 App 升级时自动清空，与编译器指纹随版本变化的契约一致，详见[持久缓存的文件](../subsystems/execution/cache-and-coherence.md#持久缓存的文件)。

## 删除、退出与崩溃行为

| 事件 | 处理 |
|---|---|
| 停止容器（`docker stop`） | 停止 Sentry、executor、`graphics:<id>` 与 `tpm:<id>`，清理管理记录及 `run/{graphics,tpm,inference}/<hex16>/`；保留 `run/inference/models/<hex16>/` 与 vTPM 持久状态 |
| 删除容器（`docker rm`） | 经 Engine `destroy` 额外移除匿名 `tpm/c/<hex32>/`（含 KeyStore 别名）与 `run/inference/models/<hex16>/`；保留具名 `tpm/n/<hex32>/`、`decorfs/` 与 `code_cache/shim/` |
| 删除文件名字 | 属性仍跟随真实 inode，已有 FD、映射或硬链接继续可用；新 inode 复用同 ID 时 decorfs 自动重置旧槽，见 [inode 生命周期与 Scrub 回收](../subsystems/decorfs/overview.md#inode-生命周期与-scrub-回收) |
| executor 退出 | 已追加的完整翻译包保留供其他实例复用，写到一半的包只占空间、不被索引 |
| 进程崩溃或掉电 | `supervisor.db` 按 SQLite WAL 恢复，`code_cache/shim/` 丢失尾部按未命中处理；decorfs 启动跑 `Quick Scrub` 并定期全量 `Host.Scrub`，见[Scrub 修复](../subsystems/decorfs/internals.md#最终一致性与-scrub-修复) |
