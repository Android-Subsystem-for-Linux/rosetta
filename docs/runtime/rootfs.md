# rootfs 是执行输入

[总体架构](../architecture/overview.md) · [appfs 宿主操作](../storage/filesystem/implementation.md) · [运行资源](assets.md) · [术语表](../guide/glossary.md)

**调用方提供已经准备好的 rootfs 和 OCI 配置。workers/core 不安装软件、不识别示例目录，也不为 BusyBox 或其他普通程序提供专用接口。**

```mermaid
flowchart TB
    Provider["调用方 / 镜像工具 / 测试夹具"] --> Root["已准备的 rootfs 目录"]
    Root --> OCI["OCI root.path + process.args"]
    OCI --> AppFS["Sentry/appfs：PrepareMount 固定宿主源"]
    AppFS --> VFS["Sentry：guest VFS"]
    VFS --> ELF["标准 execve / ELF 装载"]
    ELF --> DBT["执行端：翻译并执行"]
```

| 层次 | 职责 |
|---|---|
| App / 调用方 | 选择 rootfs、程序及参数；默认示例目录仅是 App 的选择 |
| 测试工具 | 在启动前显式提供 Linux 测试件和夹具；不是产品的自动安装逻辑 |
| Sentry / appfs | 使用通用 OCI root/bind；不根据路径安装、补齐或覆盖程序 |
| Sentry / VFS | 执行普通 guest 文件操作、权限与 ELF 装载；不认识 App 的示例内容 |

App 示例使用 `<filesDir>/rootfs` 中事先准备的程序。空数据下不会自动生成 BusyBox、hostname 或 motd；文件缺失与权限错误按正常路径返回。已有程序和虚拟属性不会在挂载前被重置。

进入 guest 后，安装工具通过普通 create/write/chmod/rename 等操作管理文件，沿用 appfs 的创建、属性与名称语义。完整内容替换由创建临时文件、写入、rename 完成，不增加整文件字节参数或软件专用 FFI。

rootfs 中的程序是调用方提供的文件系统输入。APK 的只读运行资源仍遵守[assets 供给](assets.md)：在内存与独立 guest tmpfs 中装载，不复制为宿主资源文件。框架不把默认示例转换成资源落盘的例外。
