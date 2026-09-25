# sentry 内核装配

一个 sentry worker Service 负责一个 gVisor `Kernel` 和一个 OCI 容器。worker 收到 `StageContainer` 后解析标准 OCI `config.json`，再装配平台与内核；`StartContainer` 才创建并启动 init task。内核对象由该 worker 角色实例持有，控制 RPC 不依赖包级可变单例。

装配顺序参照固定 release 的 `runsc/boot.Loader.New`：初始化用量与随机源，建立 gVisor 平台和 `pgalloc.MemoryFile`，准备 vDSO/时间源、虚拟用户与网络命名空间，调用 `Kernel.Init`，注册 VFS 类型及树外 `binfmt` 扩展，设置 host FD 导入挂载，最后按 OCI 挂载根文件系统和其他文件系统。stdio 的三个 FD 通过控制 RPC 会合并导入独立 FDTable；Go 不复制宿主进程的全局 fd 0/1/2。

未显式提供 OCI UID/GID 映射时，虚拟容器 UID/GID 0 映射到本应用的宿主身份；其他常用 ID 映射到 sentry 内部的模拟区，内建 root 对象也保留可映射身份。显式 OCI 映射由配置提供，任务能力集从 `process.capabilities` 解析；内核装配使用单独的虚拟 root 凭证，不把装配能力授给 guest。

根文件系统由独立 gofer worker 通过 gVisor LISAFS 服务提供；它从 Kotlin spawn 获得 Service 进程，由 Kratos 控制面会合，文件内容和 `DataFD` 遵循上游 gofer 协议。树外 `xattr.Provider` 接到 gofer 的扩展接口。`MapFile` 按 systrap syscallThread 顺序传映射 FD，不引入另一个 guest 执行协议。

`Start` 使用 gVisor `Kernel.CreateProcess` 与 `Kernel.Start`；`Wait` 缓存 init 退出码；`Signal`、`Exec`、`Pause`、`Resume` 调用 gVisor 内核对象的现有操作。容器状态真值由注册中心持久化，sentry 成员流负责上报。worker 进程死亡时，AMS 和 Kotlin 所有权锁提供宿主寿命信号，编排者再做容器状态收口。

当前 Android 设备测试以不执行 guest 的探针平台初始化了内核、虚拟用户身份和 VFS。测试还经 nonce 会合、Kratos RPC 和 `SCM_RIGHTS` 把根目录与一个普通文件 bind 的 LISAFS socket 交给 gofer 角色，从挂载后的两个路径读回文件，并通过同一 Gofer 路径写入、读回树外 `user.rosetta` xattr。Stage/Start/Wait 等代码已编译，但独立 FGS gofer 进程、正式 systrap 平台与 OCI init 启动尚未验证。

直接调用上游 `runsc/boot.Loader` 会把 URPC 控制器、宿主 seccomp、进程级信号转发、固定 FD 重排和 runsc 沙箱启动假设一起带进 Android Service。这里复用上游的内核装配顺序与底层包，在 `core/pkg/sentry/boot` 建立针对单 `libgojni.so` 的薄装配层。平台 `Switch` 的异步中断、guard SP 和低地址固定 ELF 的接缝尚待决议；这些未验证前，内核装配成功不能计为 baseline 通过。
