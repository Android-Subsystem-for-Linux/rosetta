# 应用数据目录与存储布局

[文档目录](../README.md) · [总体架构](overview.md) · [decorfs](../subsystems/decorfs/overview.md) · [安全模型](security.md) · [术语表](../guide/glossary.md)

**`<dataDir>`（`/data/user/0/com.github.asl.rosetta`）按单一所有权划分子目录：每个存储区仅由唯一组件定义格式并读写，无跨库事务或跨版本迁移。** Android 自动备份排除了绑定本机实例与硬件密钥的 `databases/`、`decorfs/`、`engine/`、`run/`、`tpm/`、`files/webui/` 与 `files/webui-secrets.enc`，升级采用卸载重装、从空数据开始。

```text
<dataDir>/
├── databases/supervisor.db          # :supervisor（Room）：Employee 进程树与出生快照
├── code_cache/
│   ├── shim/<group>/                # executor（Rust）：SHC3 共享 mmap 翻译缓存
│   └── inference/                   # InferenceService：模型暂存 staging/ 与编译缓存 ep_context/
├── cache/
│   └── asset-fd/                    # AssetSlices：重压缩/未对齐时的纯 EROFS 回退缓存（直映时为空）
├── decorfs/                         # framework/decorfs：state 页与 buckets/000..255/
├── engine/                          # EngineService：daemon.json、containerd.d/、docker/、run/ca-certificates.crt
├── run/                             # 跨服务运行时 UDS 端点（排除备份）
│   ├── audio/pulse/native           # AudioService（共享单例 PulseAudio）
│   ├── bluetooth/bt.sock            # BluetoothService（共享单例 P2P D-Bus）
│   ├── codec/video                  # CodecService（共享单例 P2P D-Bus）
│   ├── camera/camera                # CameraService（共享单例 P2P D-Bus）
│   ├── graphics/<hex16>/            # GraphicsService（按容器：gpu/kms/input + s/）
│   ├── inference/                   # InferenceService（按容器：<hex16>/ + models/<hex16>/）
│   └── tpm/<hex16>/tpm              # TpmService（按容器 P2P D-Bus）
├── tpm/{c,n}/<hex32>/               # TpmService：TEE 加密状态（c/ 匿名按容器 · n/ 具名持久）
├── no_backup/
│   ├── employee-slots/<slotIndex>   # EmployeeSlotHandoff：槽位出生交接 JSON
│   └── zstd-bundles/<id>/<ver>/     # ZstdBundles：按需解压固件与 .ready 标记
└── files/                           # App 层（Context.filesDir），ASL 运行时不触碰
    ├── webui-secrets.enc            # :webui（0600，TEE 加密凭据）
    ├── webui/                       # :webui：SQLite、tmp/、home/、run/ 与 .pending-restore/
    ├── projects/                    # App：WebUI Compose 绑定挂载项目目录
    ├── datastore/                   # App（Jetpack DataStore）：rosetta_prefs.preferences_pb
    └── <调用方 rootfs / checkpoints>  # 外部 rootfs 或测试夹具目录
```

---

## 存储区所有权与并发契约

| 存储区 | 唯一所有者 | 并发、持久化与清理契约 | 专题文档 |
|---|---|---|---|
| `databases/supervisor.db` | `:supervisor`（Room + `libsqliteJni.so`） | WAL、`synchronous=NORMAL`、busy timeout 5 s；仅存出生快照与槽位占用 | 下节 |
| `code_cache/shim/` | executor 缓存线程（Rust `shim`） | `SHC3` 跨进程无锁 `MAP_SHARED` 哈希表 + 目录 `flock` 追加 Zstd 包；升级时系统自动清空 | [持久缓存](../subsystems/execution/cache-and-coherence.md#持久缓存的文件) |
| `code_cache/inference/` | `InferenceService` | `staging/` 加载完即删；`ep_context/` 原子重命名缓存并按版本自动淘汰 | [加速推理](../subsystems/inference/overview.md) |
| `cache/asset-fd/` | `AssetSlices`（`framework/foundation`） | 直映 16 KiB 对齐 `libasl.erofs.*.so` 时为空并自动清扫；仅回退路径按指纹原子落盘 | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `no_backup/employee-slots/` | `EmployeeSlotHandoff` | `:supervisor` 原子 `rename` 写入，`:employeeN` 实例化单次读取；死亡先验 ID 删除，`recover()` 清孤儿 | [服务与进程树](../subsystems/process/architecture.md) |
| `no_backup/zstd-bundles/` | `ZstdBundles` | 进程内锁 + 文件锁原子解压并感知 APK 指纹变化；`:supervisor` 后台回收已卸载分包孤儿 | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `decorfs/` | `framework/decorfs`（Sentry / Engine） | `AFS2`/`AFM2` 共享 `mmap` + `attrEpoch` + 256 桶 `flock` + 两级 Scrub | [decorfs 内部](../subsystems/decorfs/internals.md) |
| `engine/` | `EngineService` | 上游 boltdb + decorfs 解层清理；`run/ca-certificates.crt` 启动期写入一次 `0600` 快照 | [容器引擎](../subsystems/engine/overview.md#进程目录与配置) |
| `run/{audio,bluetooth,codec,camera}/` | 对应共享单例服务 | 全局单一监听端点，多容器复用；`audio/pulse/` 保留目录 inode | 各子系统文档 |
| `run/{graphics,inference,tpm}/<hex16>/` | `EngineService` 建目录、对应服务监听 | `SHA-256(containerId)` 前 16 位防 `sun_path` 溢出；容器停止即移除（保留 `inference/models/<hex16>/` 至 `docker rm`） | 各子系统文档 |
| `tpm/{c,n}/<hex32>/` | `TpmService` | AndroidKeyStore AES-256-GCM 同目录原子写回；`c/` 随 `docker rm` 销毁、`n/` 跨容器持久保留 | [虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `files/webui-secrets.enc` · `files/webui/` | `:webui`（`libsqliteJni.so`） | `KeyStoreEnvelope` 加密（零明文临时文件）；SQLite WAL；`.pending-restore/` 启动前两阶段恢复 | [App 与启动架构](app-ui.md) |
| `files/projects/` · `files/datastore/` | App 主进程 | Compose 项目绑定目录；Preferences DataStore 原子写回 | [App 与启动架构](app-ui.md) |

---

## `supervisor.db`：事务与 Employee 出生记录

```mermaid
flowchart TB
    R["挂起短事务：预留 Employee 与组件槽并提交"] --> B["事务外：执行 AMS 绑定、Binder 连接与初始化"]
    B -->|"成功"| U["短事务：条件更新为 READY"]
    B -->|"失败或取消"| D["停止原实例并等待 Binder 死亡确认"]
    D --> F["短事务：释放组件槽占用"]
```

Employee 出生记录与父进程、名字在同一挂起短事务中提交；事务外执行 Binder/I/O/等待且不反向取管理器锁。高频 executor 借还仅改 Sentry 内存，不写 Room。FD、Binder、地址窗口与原生指针不入库。

| 字段 | 契约 |
|---|---|
| `employee_id`、`employee_type` | 实例与角色标识；类型源自 `EmployeeFactory` SPI 注册 |
| `arguments_json` | `KSerializer` 保存的不可变启动参数（Sentry 含 OCI 原文与 `bundlePath`，供 `state` 快照使用） |
| `parent`、`name` | 创建者 ID（顶层为空）；全表唯一 Employee 名字（顶层与具名子进程共用），见[进程树](../subsystems/process/architecture.md#进程树) |
| `component` | 512 槽位唯一约束；原实例 Binder 确认死亡后才释放 |
| `state`、`instance_token`、`pid`/`uid`、`exit_code` | 生命周期与退出码诊断字段；不能替代原 Binder 死亡确认 |
| `supervisor_state.boot_count` | 限定同一次设备启动内的认养，设备重启后同事务清空 `employees` 表，见[设备重启](../subsystems/process/lifecycle.md#错误engine-重启与设备重启) |

---

## 删除、退出与崩溃行为

| 事件 | 处理 |
|---|---|
| `docker stop` | 停止 Sentry、executor、`graphics`、`tpm` 并移除 `run/{graphics,tpm,inference}/<hex16>/`；保留 `run/inference/models/<hex16>/` 与 vTPM 持久状态 |
| `docker rm` | 额外销毁匿名 `tpm/c/<hex32>/`（含 KeyStore 别名）与 `run/inference/models/<hex16>/`；保留具名 `tpm/n/<hex32>/`、`decorfs/` 与 `code_cache/shim/` |
| 删除文件名字 | 属性跟随真实 inode，已有 FD/mmap/硬链接继续有效；新 inode 复用同 ID 时 decorfs 重置旧槽 |
| executor 退出 | 已追加的完整 `SHC3` 翻译包保留供跨进程复用；未写完尾部不入索引 |
| 进程崩溃或掉电 | `supervisor.db` 按 WAL 恢复、`code_cache/shim/` 丢失尾部按未命中处理；decorfs 启动跑 `Quick Scrub` 并定期全量 `Host.Scrub` |
