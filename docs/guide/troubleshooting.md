# 排查运行问题

[文档目录](../README.md) · [运行容器](running.md) · [能力与限制](../architecture/overview.md#已知限制)

先定位失败发生在哪一步，再检查对应日志。保留命令、退出码和 stderr；没有退出结果不能当作程序成功。

```mermaid
flowchart TD
    Start["命令没有得到预期结果"] --> Connect{"adb 能看到指定设备？"}
    Connect -->|否| Device["检查序列号、USB 调试与授权"]
    Connect -->|是| Service{"能连接管理服务？"}
    Service -->|否| UI["打开已安装 App，查看 CLI 错误"]
    Service -->|是| Load{"程序开始执行？"}
    Load -->|否| Input["检查设备上的 rootfs、命令和依赖库"]
    Load -->|是| Result["核对退出码、错误输出及兼容范围"]
```

## 连接与启动

| 现象 | 检查与处理 |
|---|---|
| 多台设备时连错目标 | 用 `adb devices -l` 查看设备，在命令前传 `--device <序列号>`，例如 `devtools --device <序列号> runsc list`；它优先于 `ANDROID_SERIAL` |
| CLI 提示未知选项或多余参数 | 用 `devtools --help`、`devtools runsc --help` 或 `devtools runsc help <命令>` 核对支持范围；`--device` 放在 `devtools` 之后、二级命令之前，`--bundle`、`--all` 等子命令选项放在容器 ID 前 |
| CLI 等待前台服务或提示启动被拒绝 | 正常打开一次 App 主界面，再按 CLI 错误定位。部分 ROM 对后台启动有额外限制 |
| 安装 APK 后容器消失 | 包管理器会重启应用。部署前先结束容器；不要在测试或运行期间安装 |
| 命令中途断线 | 首次业务 Start 发送后不会自动重放。先用 `list`/`state` 核对状态，再决定下一次操作，见[故障与提交边界](../subsystems/devtools/protocol.md#期限背压与故障处理) |

## 文件和程序

| 现象 | 检查与处理 |
|---|---|
| 提示找不到程序或解释器 | `config.json` 在宿主机上，`root.path` 指向 Android 上的目录。核对命令在 guest 根目录中是否存在、是否有执行权限，以及 ELF 需要的加载器和库 |
| x64 程序缺少共享库 | 被 Box64 包装的系统库由运行资源提供；未被包装的应用库由 rootfs 提供。`BOX64_LD_LIBRARY_PATH` 使用 guest 路径 |
| 文件显示 root 属主，但仍被拒绝 | guest 的 UID 0 不是 Android root。宿主身份、只读挂载和系统策略仍然生效，见 [decorfs 所有权与权限](../subsystems/storage/overview.md#所有权权限扩展属性与-inode-生命周期) |
| App 的 cache 目录内容消失 | 缓存目录可能被 Android 回收。持久输入放在 `files/` 等调用方管理的目录，并检查 `/data` 空间；不存在适用于所有设备的固定剩余空间阈值 |
| 终端 ioctl 或窗口控制失败 | 当前保留真实宿主错误，不提供 TTY 降级，见[终端边界](../subsystems/kernel/capabilities.md#真实-pty-fd) |
| App 不在前台时容器明显变慢 | 系统按进程状态把进程放进调度组（cpuset 与 cpu cgroup），见 [Worker 的调度组](../subsystems/workers/management.md#调度组)。App 界面在前台时整棵 Worker 树在 `top-app`；不在前台时退回 `foreground` 或更低，容器线程多数时间只在小核上运行。华为 YAL-AL10（Android 10）上 App 不可见时所有 Rosetta 进程都在 `background` cpuset，只能用 2 个小核。`adb shell cat /proc/<PID>/cpuset` 查看当前分组。性能测量要注明这一点 |
| 未支持指令、信号或系统调用差异 | 先核对[当前限制](../architecture/overview.md#已知限制)与 [x86_64 兼容层](../subsystems/execution/x64-compat.md)，不要根据一次失败直接判断是哪一层的问题 |

## 提交问题时带上什么

| 信息 | 为什么需要 |
|---|---|
| 源码提交、APK 类型与 SHA-256 | 确认实际运行的产物；debug/release 性能不同 |
| 设备型号、Android API、页大小 | 定位平台能力与宿主限制 |
| 原命令、OCI 配置、程序与库的版本 | 重现输入；报告前删去其中的私密数据 |
| 完整退出码、stdout/stderr、最小复现步骤 | 区分启动失败、程序失败、超时和缺失输出 |

维护者的进一步验证入口见[测试](../testing/overview.md)。已有结论和未覆盖范围见[验收结果](../results/acceptance.md)。
