# rootfs 是执行输入

[总体架构](../architecture/overview.md) · [decorfs](../storage/decorfs/overview.md) · [运行资源](assets.md) · [术语表](../guide/glossary.md)

**调用方提供已经准备好的 rootfs 和 OCI 配置。workers/core 不安装软件、不识别示例目录，也不为 BusyBox 或其他普通程序提供专用接口。**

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

进入 guest 后，安装工具通过普通 create/write/chmod/rename 等操作管理文件，沿用 decorfs 的创建、属性与名称语义。完整内容替换由创建临时文件、写入、rename 完成，不增加整文件字节参数或软件专用 FFI。

rootfs 中的程序是调用方提供的文件系统输入。APK 的只读运行资源按目录挂载，详见[资源供给](assets.md)。框架不把默认示例转换成资源落盘的例外。
