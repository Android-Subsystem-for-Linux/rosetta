# rootfs 是执行输入

[总体架构](../architecture/overview.md) · [decorfs](../storage/decorfs/overview.md) · [运行资源](assets.md) · [术语表](../guide/glossary.md)

**调用方提供已经准备好的 rootfs 和 OCI 配置。core 不安装软件、不识别示例目录，也不为 BusyBox 或其他普通程序提供专用接口。**

```mermaid
flowchart TB
    Provider["调用方 / 镜像工具 / 测试夹具"] --> Root["已准备的 rootfs 目录"]
    Root --> OCI["OCI root.path + process.args"]
    OCI --> DecorFS["Sentry/decorfs：PrepareMount 固定宿主源"]
    DecorFS --> VFS["Sentry：guest VFS"]
    VFS --> ELF["标准 execve / ELF 装载"]
    ELF --> DBT["执行端：翻译并执行"]
```

| 层次 | 职责 |
|---|---|
| App / 调用方 | 选择或自行写入 rootfs、程序及参数；控制台示例由 App 准备 |
| 测试工具 | 在启动前显式提供 Linux 测试件和夹具；不是产品的自动安装逻辑 |
| Sentry / decorfs | 使用通用 OCI root/bind；不根据路径安装、补齐或覆盖程序 |
| Sentry / VFS | 执行普通 guest 文件操作、权限与 ELF 装载；不认识 App 的示例内容 |

App 示例使用 `<filesDir>/rootfs`。控制台运行命令前，App 作为调用方从 APK 自带资源写入示例 BusyBox、常用 applet 链接（含 `ip`、`nc`、`nslookup`、`ping`、`wget`）、指向[网关 DNS](network.md#dns) 的 `/etc/resolv.conf` 与基础目录；已存在的文件保持原样。Sentry/decorfs 不参与该准备过程，文件缺失与权限错误按正常路径返回，已有程序和虚拟属性不会在挂载前被重置。

## 分层 rootfs

容器引擎这类调用方用镜像层组成 rootfs，按 containerd `CreateTaskRequest.rootfs` 的形式在 `SentryRole.Arguments.rootfs` 里给出一个挂载，这时 spec 的 `root.path` 不使用。宿主没有 mount 权限，overlay 在 Sentry 里用 gVisor overlay 组装，每层是一个普通的 decorfs 挂载：

| 挂载 | 组装方式 |
|---|---|
| `overlay`，选项 `lowerdir=上层:…:底层`、可选 `upperdir=`、`workdir=` | upperdir 为可写层，lowerdir 依次为只读层；没有 upperdir 时整个根只读。`workdir`、`index`、`userxattr` 选项对 gVisor overlay 无作用，其他选项报错 |
| `bind`，选项 `ro`/`rw`/`rbind` | 单个层目录直接作根 |

overlay 保留 4096 个无引用的 dentry（[`MaxCachedDentries`](../gvisor/fork.md#补丁系列)）：只有这个 Sentry 改动这些层，下层是不可变的镜像快照，上层是容器自己的可写层。不缓存时每次路径解析都要在每一层重新查找每一级目录；真机（YAL-AL10，debug APK，dsh 镜像）上对同一目录里 200 个文件轮流 stat 每次从 77 µs 降到 13 µs，目录枚举每项从 9.4 µs 降到 2.0 µs。每个缓存的 dentry 在找到这个名字的每一层固定一个 decorfs dentry 与宿主 FD，Sentry 的 RLIMIT_NOFILE 是 32768。

层目录保存 OCI 层格式：App UID 不能创建 Linux overlayfs 用的 0:0 字符设备，删除 X 记为空的普通文件 `.wh.X`，由打开 [`OCIWhiteouts`](../gvisor/fork.md#补丁系列) 的 gVisor overlay 解释；`.wh.` 开头的名字对 guest 不存在，名字上限比宿主少 4。不透明目录是 decorfs 属性表里的 `trusted.overlay.opaque`。

两种 rootfs 都与上游 runsc 相同：init 的工作目录不存在时由 Sentry 以 0755 创建，再按 `root.readonly` 设为只读；`process.args[0]` 不含 `/` 时，按 `process.env` 的 `PATH` 在 guest 里查找。

进入 guest 后，安装工具通过普通 create/write/chmod/rename 等操作管理文件，沿用 decorfs 的创建、属性与名称语义。完整内容替换由创建临时文件、写入、rename 完成，不增加整文件字节参数或软件专用 FFI。

rootfs 中的程序是调用方提供的文件系统输入。APK 的只读运行资源按目录挂载，详见[资源供给](assets.md)。框架不把默认示例转换成资源落盘的例外。
