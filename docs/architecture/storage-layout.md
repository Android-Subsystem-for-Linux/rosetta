# 应用数据目录与存储布局

[文档目录](../README.md) · [总体架构](overview.md) · [decorfs](../subsystems/decorfs/overview.md) · [安全模型](security.md) · [术语表](../guide/glossary.md)

**`<dataDir>`（`/data/user/0/com.github.asl.rosetta`）按「单一所有权」划分子目录：每个存储区只由唯一组件定义格式并读写，不存在跨库事务或跨版本迁移。** Android 自动备份已排除绑定本机实例与硬件密钥的 `databases/`、`decorfs/`、`engine/`、`run/`、`tpm/`、`files/webui/` 和 `files/webui-secrets.enc`；应用升级采用卸载重装、从空数据开始。

```text
<dataDir>/
├── databases/supervisor.db          # :supervisor（Room）：Employee 进程树与出生快照
├── code_cache/
│   ├── shim/<group>/                # executor（Rust）：SHC3 共享 mmap 翻译缓存
│   └── inference/                   # InferenceService：模型暂存 staging/ 与编译缓存 ep_context/
├── cache/
│   └── asset-fd/                    # AssetSlices：未对齐或映射受限时的纯 EROFS 回退缓存（直映时为空）
├── decorfs/                         # framework/decorfs：state 页、l2s.intent 与 buckets/000..255/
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
│   └── employee-slots/<slotIndex>   # EmployeeSlotHandoff：槽位出生交接 JSON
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
| `databases/supervisor.db` | `:supervisor`（Room + `libsqliteJni.so`） | WAL 模式、`synchronous=NORMAL`、busy timeout 5 s；只存进程启动（出生）快照和槽位占用状态 | 下节 |
| `code_cache/shim/` | executor 缓存线程（用 Rust 编写的 `shim`） | `SHC3` 跨进程无锁 `MAP_SHARED` 哈希表 + 目录 `flock` 追加 Zstd 包；升级时系统自动清空 | [持久缓存](../subsystems/execution/cache-and-coherence.md#持久缓存的文件) |
| `code_cache/inference/` | `InferenceService` | `staging/` 加载完即删；`ep_context/` 原子重命名缓存并按版本自动淘汰 | [加速推理](../subsystems/inference/overview.md) |
| `cache/asset-fd/` | `AssetSlices`（`framework/foundation`） | 当 `libasl.erofs.*.so` 满足 16 KiB 对齐可直接映射时，此目录保持为空并自动清扫；只有走回退路径时才按指纹原子落盘 | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `no_backup/employee-slots/` | `EmployeeSlotHandoff` | `:supervisor` 通过原子 `rename` 写入，`:employeeN` 实例化时只读一次；进程死亡先核对 ID 再删除，`recover()` 负责清扫孤儿文件 | [服务与进程树](../subsystems/process/architecture.md) |
| `decorfs/` | `framework/decorfs`（Sentry / Engine） | `AFS2`/`AFM2` v3（32-bit CRC32C）共享 `mmap` + `attrEpoch` + 256 桶 `flock` + `l2s.intent` 与两级 Scrub | [decorfs 内部](../subsystems/decorfs/internals.md) |
| `engine/` | `EngineService` | 上游 boltdb 与 decorfs 的各镜像层解包与清理；`run/ca-certificates.crt` 启动时写入一次 `0600` 快照 | [容器引擎](../subsystems/engine/overview.md#进程目录与配置) |
| `run/{audio,bluetooth,codec,camera}/` | 对应共享单例服务 | 全局单一监听端点，多容器复用；`audio/pulse/` 保留目录 inode | 各子系统文档 |
| `run/{graphics,inference,tpm}/<hex16>/` | `EngineService` 建目录、对应服务监听 | 用 `SHA-256(containerId)` 前 16 位作目录名，防止超过 Unix socket `sun_path` 长度上限；容器停止立刻移除（`inference/models/<hex16>/` 保留到 `docker rm`） | 各子系统文档 |
| `tpm/{c,n}/<hex32>/` | `TpmService` | 用 AndroidKeyStore AES-256-GCM 加密并在同目录原子写回；`c/` 随 `docker rm` 销毁、`n/` 跨容器持久保留 | [虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `files/webui-secrets.enc` · `files/webui/` | `:webui`（`libsqliteJni.so`） | `KeyStoreEnvelope` 加密（全程不落明文临时文件）；SQLite 走 WAL 模式；`.pending-restore/` 用于启动前两阶段恢复 | [App 与启动架构](app-ui.md) |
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

Employee 的启动（出生）记录、父进程与名字在同一个挂起短事务中提交；事务外再执行 Binder 通信、I/O 和等待，且不反向去抢管理器锁。高频的 `executor` 借用与归还只修改 Sentry 内存，不写 Room 数据库。文件描述符（FD）、Binder 句柄、地址窗口和原生指针一律不入库。

| 字段 | 契约 |
|---|---|
| `employee_id`、`employee_type` | 实例与 `EmployeeType` 标识；类型源自 `EmployeeFactory` SPI 注册 |
| `arguments_json` | 用 `KSerializer` 保存的不可变启动参数（Sentry 中包含 OCI 原文与 `bundlePath`，供 `state` 快照使用） |
| `parent`、`name` | 创建者 ID（顶层服务为空）；全表唯一的 Employee 名字（顶层服务与具名子进程共用），见[进程树](../subsystems/process/architecture.md#进程树) |
| `component` | 512 槽位唯一约束；必须等原实例 Binder 确认死亡后才释放 |
| `state`、`instance_token`、`pid`/`uid`、`exit_code` | 记录生命周期与退出码，方便排错；不能拿这些字段代替原 Binder 的死亡确认 |
| `supervisor_state.boot_count` | 只允许接管（认养）同一次设备开机内的存活进程；设备重启后会在同一事务中清空 `employees` 表，见[设备重启](../subsystems/process/lifecycle.md#错误engine-重启与设备重启) |

---

## 删除、退出与崩溃行为

| 事件 | 处理 |
|---|---|
| `docker stop` | 停止 Sentry、executor、`graphics`、`tpm` 并移除 `run/{graphics,tpm,inference}/<hex16>/`；保留 `run/inference/models/<hex16>/` 与 vTPM 持久状态 |
| `docker rm` | 额外销毁匿名 `tpm/c/<hex32>/`（含 KeyStore 别名）与 `run/inference/models/<hex16>/`；保留具名 `tpm/n/<hex32>/`、`decorfs/` 与 `code_cache/shim/` |
| 删除文件名字 | 属性跟着真实 inode 走，已经打开的 FD、mmap 映射和硬链接继续有效；如果新 inode 复用了旧 ID，decorfs 会自动重置旧槽位 |
| executor 退出 | 已经完整追加写入的 `SHC3` 翻译包会保留，供跨进程复用；没写完的尾部不加入索引 |
| 进程崩溃或掉电 | `supervisor.db` 按 SQLite WAL 自动恢复，`code_cache/shim/` 丢失未写完的尾部时当作缓存未命中处理；decorfs 启动时会先跑 `Quick Scrub`，并定期执行全量 `Host.Scrub` |
