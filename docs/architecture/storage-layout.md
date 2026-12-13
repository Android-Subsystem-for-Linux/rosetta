# 应用数据目录与存储布局

[文档目录](../README.md) · [总体架构](overview.md) · [decorfs](../subsystems/storage/overview.md) · [安全模型](security.md) · [术语表](../guide/glossary.md)

**Rosetta 在 Android `<dataDir>`（`/data/user/0/com.github.rosetta.app`）下按单一所有权划分子目录：每个存储区只由一个组件定义格式并读写，没有跨库事务或跨版本迁移逻辑。** 升级或切换构建采用卸载重装、从空数据开始；Android 自动备份与设备迁移规则（`backup_rules.xml` / `data_extraction_rules.xml`）明确排除了 `databases/` 域（`supervisor.db` 绑定当前安装实例）。

```text
<dataDir>/
├── databases/supervisor.db          # Supervisor（Kotlin / Room）：Worker 进程树与启动快照
├── code_cache/shim/<group>/         # executor 缓存线程（Rust）：Bitcask 两代追加 DBT 翻译缓存
├── filesystem/                      # Sentry / Engine（Go decorfs）：state 页、256 桶属性表与 l2s 承载对象
├── engine/                          # EngineRole（Go dockerd）：daemon.json、containerd 镜像层与 docker.sock
├── cache/asset-fd/                  # Supervisor：AppFuse 不可用时的匿名资产副本暂存（启动即清）
└── files/
    ├── datastore/                   # App（Jetpack DataStore）：AppPreferences 与 DisplayPreferences
    ├── audio/pulse/native           # AudioRole：常驻全局 PulseAudio Unix socket（保留父目录同 inode）
    ├── d/<hex16>/                   # DisplayRole：按容器派生的 Wayland(s/wayland-0)、Kumquat(gpu) 与 Video(video)
    └── <调用方 rootfs / checkpoints>  # 测试夹具或 runsc 用户提供的外部目录
```

| 存储区 | 保存内容 | 唯一所有者 | 引擎与并发机制 |
|---|---|---|---|
| `databases/supervisor.db` | `workers`、`supervisor_state` | `:supervisor`（Kotlin / Room） | `AndroidSQLiteDriver`（系统 SQLite）、WAL、`synchronous=NORMAL`、busy timeout 5 s |
| `code_cache/shim/` | 按代追加的翻译包与索引 | executor 缓存线程（Rust shim） | Bitcask 追加写文件 + 目录 `flock`，见[持久缓存的文件](../subsystems/execution/cache-and-coherence.md#持久缓存的文件) |
| `filesystem/` | guest owner、xattr、l2s 计数、冷路径 DAC 撤销记录与承载对象 | Go decorfs（Sentry 与 Engine 宿主 API 共用） | `AFS2`/`AFM2` 共享 `mmap` + `state` seqcount/attrEpoch + 256 桶目录 `flock` + Scrub 修复，见[decorfs 内部实现](../subsystems/storage/internals.md) |
| `engine/` | `daemon.json`、containerd content/snapshot、`run/docker.sock` | `EngineRole`（dockerd + embedded containerd） | 上游 boltdb + decorfs 宿主 API 清理与解层，见[容器引擎](../subsystems/engine/overview.md#进程目录与配置) |
| `files/datastore/` | 通知权限提示标记（`AppPreferences`）、显示缩放与触控偏好（`DisplayPreferences`） | App 主进程（Jetpack DataStore） | Preferences DataStore 原子写回 |
| `files/audio/pulse/` | 全局 PulseAudio 端点 `native` | `AudioRole` | 永久保留目录 inode，重启仅重建 socket，见[音频子系统](../subsystems/media/audio.md) |
| `files/d/<hex16>/` | 单容器 `s/wayland-0`、`gpu`、`video` 套接字 | `EngineRole` 创建目录、`DisplayRole` 监听 | `SHA-256(containerId)` 前 16 位避免 108 B `sun_path` 溢出，容器删除时移除 |

---

## `supervisor.db`：事务与 Worker 出生记录

```mermaid
flowchart TB
    R["挂起短事务：预留 Worker 与组件槽并提交"] --> B["事务外：执行 AMS 绑定、Binder 连接与初始化"]
    B -->|"成功"| U["短事务：条件更新为 READY"]
    B -->|"失败或取消"| D["停止原实例并等待 Binder 死亡确认"]
    D --> F["短事务：释放组件槽占用"]
```

Worker 的启动记录与它的父进程、名字在同一挂起短事务中提交。事务不包住 Binder、文件 I/O、角色回调或死亡等待，也不反向获取管理器锁。高频 executor 借出与归还只改 Sentry 内存，不写 Room。

| 字段 | 契约 |
|---|---|
| `WorkerId`、`role_key` | 标识实例及角色；角色名来自 `RoleFactory` 注册，不使用中央角色枚举 |
| `arguments_json` | `RoleFactory` 提供 `KSerializer`，用 `kotlinx.serialization` 保存不可变启动参数；Sentry 参数含 OCI 原文与 runsc `bundlePath`，供 [`state` 快照](../subsystems/devtools/overview.md#state)使用 |
| `parent`、`name` | 创建者 `WorkerId`（顶层为空）；全表唯一的 Worker 名字（顶层与具名子 Worker 共用），见[进程树](../subsystems/workers/architecture.md#进程树) |
| `component` | 512 槽位统一唯一约束；原实例 Binder 确认死亡后才释放槽位 |
| `state`、`instance_token`、`pid`/`uid` | 生命周期状态与诊断身份，不能代替原 Binder 的死亡确认 |
| `exit_code` | Worker 经 `IWorkerHost.exited` 报告的退出码；命名非常驻顶层 Worker 死亡后与 `DEAD` 记录一并保留 |
| `supervisor_state.boot_count` | 限定同一次设备启动内的认养恢复，设备重启后在同一事务中清空 `workers` 表，见[设备重启](../subsystems/workers/lifecycle.md#错误engine-重启与设备重启) |

FD、Binder、地址窗口和原生指针均不进入快照；Parcelable 仅用于 IPC。

## `code_cache/shim`：翻译缓存

所有 executor 共享同一目录，由 Rust 直接读写并按编译条件与来源内容复用（不按容器分区）。放在 Android `Context.codeCacheDir` 下，系统在 App 升级时自动清空，与编译器指纹随版本变化的契约天然一致，详见[持久缓存的文件](../subsystems/execution/cache-and-coherence.md#持久缓存的文件)。

## 删除、退出与崩溃行为

| 事件 | 处理 |
|---|---|
| 删除容器 | 停止其 Sentry、executor 及 `display:<id>` 子进程，删除管理记录与 `files/d/<hex16>/`；不清理共享的 `filesystem/` 属性与 `code_cache/shim/` |
| 删除文件名字 | 属性仍跟随真实 inode，已有 FD、映射或其他硬链接继续使用；确认新 inode 复用同 ID 时 decorfs 自动重置旧槽，见 [inode 生命周期](../subsystems/storage/overview.md#inode-生命周期) |
| executor 退出 | 已追加的完整翻译包保留供其他实例复用，写到一半的包只占空间、不被索引 |
| 进程崩溃或掉电 | `supervisor.db` 按 SQLite WAL 恢复；`code_cache/shim/` 不 fsync，丢失尾部按未命中处理；decorfs 进程崩溃由待办决定记录幂等恢复，掉电不保证跨属性表与宿主目录原子落盘，见[操作恢复](../subsystems/storage/internals.md#操作恢复) |
