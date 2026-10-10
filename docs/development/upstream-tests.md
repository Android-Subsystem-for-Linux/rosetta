# 上游 syscall 测试接入

[文档目录](../README.md) · [总 review](../architecture/overview.md#api36-能力与测试接入-review) · [内核装配](../runtime/kernel-capabilities.md) · [统一验收](validation.md)

**原版 arm64 ELF、完整活动子项、每目标 600 秒、最多两个活跃测试 Kernel。缺少夹具必须补齐；真实宿主拒绝与未定位异常保留原始失败。**

## 运行路径

```mermaid
flowchart TB
    Input["固定 release / ELF 指纹<br/>OCI 输入与子项清单"] --> Fixtures["先运行外部 IPC / PTY 阶段<br/>一次 Android instrumentation"]
    Fixtures --> SDK["夹具使用真实 App UID / SELinux 域<br/>经既有 Binder 启动容器"]
    SDK --> Done["全部容器 / FD / helper 回收"]
    Done --> CLI["其他目标经现有 runsc gRPC / Binder<br/>原产品执行链"]
    CLI --> Report["逐子项日志 / 退出码 / 覆盖集合<br/>目标汇总与同产物 baseline"]
```

宿主 UDS、connector、FIFO 和 PTY 使用 App 内 Android SDK/JNA 夹具。普通 `run-as` helper 的 UID 相同不等于 SELinux 域相同，不能代替实际 App 夹具。

外部夹具阶段使用一次 instrumentation，结束并确认回收后再开始 CLI 阶段。禁止在正在运行的 CLI 目标之间反复启动 instrumentation，因为 AMS 会在 instrumentation 起止时终止目标包进程。夹具只存在于 Android 测试 APK，不进入产品角色、Service 或协议。

## 子项隔离与分片

运行前用原 ELF 枚举活动 GTest 子项，保存完整列表；套用固定[上游测试声明](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/test/syscalls/BUILD)与[runner 的分片选择](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/test/runner/main.go#L1140)。测试失败后继续其余子项，不能因第一个 assert 中止整目标覆盖。

| 目标 | Kernel / 夹具生命周期 |
|---|---|
| cgroup、connect_external、bind_external、pipe_external、socket_inet_loopback_isolated | one_sandbox=False：每个活动子项使用新容器、新 Kernel；外部夹具按子项重建 |
| socket_stress | 上游 most_shards=8；按原索引算法分成 8 组，每组新 Kernel，组内保持上游同 sandbox 行为 |
| host_pty、mount、socket_bind_to_device、socket_bind_to_device_sequence、sigstop、socket_bind_to_device_distribution | 保持原 ELF 的整目标运行；不拆 distribution 的 16 项来代替吞吐优化 |

隔离/分片目标作为一个批次运行，批内最多两个 Kernel，期间不启动其他目标；普通目标沿用 Jobs2。600 秒从目标准备/枚举开始计算，覆盖全部子项/分片，不为每个子项重新给 600 秒。超时记录正在运行与尚未执行的子项；枚举失败、过滤零匹配或不完整覆盖均不能记 PASS。

stdout/stderr 分开保存，防止混流打断 GTest 标记。固定 arm64 ELF 明确未链接测试项时，仍执行原入口并单列 `empty_compiled_target`，原 rc=0 不代表相应 x86 能力可用；不使用按目标名称设置的通过名单。原测试在最后一个 body 主动成功退出时，保存启动标记与进程退出结果；前面的子项必须有结束标记，断言失败仍判失败。

## 12 项接入与验收

| 目标 | 必须完成的前提 / 验收 |
|---|---|
| host_pty_test | 创建真实 PTY，副端经原 stdin FD 路径导入 guest；TEST_HOST_PTY_FD=0；完整运行 2 项，验证终端属性、控制终端、窗口尺寸和 SIGWINCH；真实 ioctl 拒绝单列 |
| connect_external_test | stream/seqpacket echo 与 bound-but-not-listening socket、dgram null receiver；目录挂载和单 socket 挂载、TEST_UDS_TREE / TEST_UDS_ATTACH_TREE；覆盖全部 10 项 |
| bind_external_test | host connector 等待 guest 创建普通/epoll socket，保持 echo 客户端；TEST_CONNECTOR_TREE、host-uds=create；两组 4 项及其余 hardlink 子项全部运行；hardlink 保留真实权限/文件系统错误 |
| pipe_external_test | 原字节序列的 host FIFO writer/reader；目录与单 FIFO 挂载、TEST_FIFO_TREE / TEST_FIFO_ATTACH_TREE、host-fifo=open；完整覆盖双向 4 项 |
| socket_bind_to_device_test | 初始 netstack 预置虚拟 eth1；不操纵 Android 网卡；完整 16 项 |
| socket_bind_to_device_sequence_test | 预置 eth0…eth4，满足四个不同 device_id 对 eth1…eth4 的需求；GetDevice 不进入创建宿主 Tunnel 分支；完整 42 项 |
| cgroup_test | 上游 7 个 v1 controller 的内部登记、容器挂载与初始成员；逐子项新 Kernel，完整 56 项；验证控制文件、proc、迁移与管理语义 |
| mount_test / MountMax | 正式 Gofer 根通过原 VFS 连接计数；对齐 proc mounts 与 mount-max，保持原整目标与现有上游 skip |
| socket_inet_loopback_isolated_test | 按 one_sandbox=False 完整运行 166 项；隔离固定端口/连接状态后再判断双栈错误 |
| socket_stress_test | 按上游 8 shard 完整覆盖 33 项，再定位残留端口释放/复用/TIME_WAIT 异常；不修改原 ELF 或端口测试逻辑 |
| sigstop_test | 完整 5 项；第四项单独与整目标对照，观察 100 线程 × 10 次 fork 的进度、等待、进程/内存与信号状态；区分竞态、等待逻辑和吞吐 |
| socket_bind_to_device_distribution_test | 原 16 项、每项原 10000 次工作量、单 Kernel，全部在 600 秒内完成；保持 TCP/UDP 分布与内容检查 |

UDS connect 在 Sentry 的可选元数据扩展处投影真实 HostOwner，避免把虚拟 UID/GID 作为宿主切换凭据；接入细节见[内核装配](../runtime/kernel-capabilities.md#宿主-uds-的身份)。Native helper 失败与 guest 失败分开记录，均不得当作通过。

## 定位与性能

```mermaid
flowchart LR
    Preconditions["先对齐运行前提"] --> Single["原子项 / 原整目标对照"]
    Single --> Observe["耗时与进度<br/>CPU / PSS / FD / Worker / 等待栈"]
    Observe --> Cause["区分接入、宿主拒绝<br/>产品 bug、未定位异常"]
    Cause --> Fix["最小修正 / 定点复验"]
    Fix --> Full["全子项覆盖 / 同预算验收"]
```

吞吐先区分 DBT 执行、syscall 交接、netstack 与调度等待，再修改相应位置；诊断产物与最终产物分开。采样不向最终产品增加热路径日志、逐调用统计或诊断协议。不能通过增大超时、减小循环次数、修改 ELF、减少子项、关闭已承诺检查或改变 guest CPU 数掩盖失败。

## 实施与冻结

| 范围 | 修改 |
|---|---|
| tests/upstream/runner.sh、case_config.py、README.md | 对齐本表前提、隔离/分片、600 秒批次预算、原始 ELF/输入/覆盖指纹与结果汇总 |
| app/src/androidTest/.../UpstreamHostFixtureTest.kt | App 域原生夹具、一次运行完整阶段、全部子项结果与可靠清理 |
| [内核装配文件](../runtime/kernel-capabilities.md#实施边界) | root mount、虚拟 cgroup/NIC 与 connect 既有扩展接缝 |
| 已定位到的 DBT / systrap 适配或普通代码 | 仅按证据修正；任何新增内核/systrap 功能先核实用户态方案并另行 review |

部署卸载重装。最终冻结 APK/测试 APK/runsc/原 ELF/输入及环境，在同一安装产物上复验全部失败目标后运行完整 255；保留原 231 与上一冻结 240 通过集合逐项零回退要求。历史 APK `5af5e62d…f14116` 的成绩仅作比较，不能记到新产物。

本轮保留 48TiB MapFixed64 不支持、实验 io_uring/nftables 关闭、TTY 不降级及真实宿主错误；原 systrap/LISAFS、assets-only、普通 UID/512 Worker 与既定角色结构保持不变。
