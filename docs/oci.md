# OCI 容器接入

`IRosettaGateway.create` 的 `specJson` 是 OCI Runtime `config.json` 原文。应用演示页按 OCI 1.0.2 生成 `ociVersion`、`root.path`、`process.user/args/env/cwd` 和 `linux.namespaces`。`root.path` 指向应用私有目录中的 arm64 根文件系统。stdio 仍由三个 `ParcelFileDescriptor` 传入，在 Go 控制 RPC 上经 cookie 与 `SCM_RIGHTS` 会合。

gateway 只负责查找当前编排者并转发请求；编排者在持久容器表中登记、定位具体 sentry worker，再调用执行面。控制 RPC 的 `create`、`start`、`wait`、`state`、`signal`、`exec`、`pause`、`resume`、`delete` 已在 Android 设备上以模拟 worker 验证转发、状态与 FD 所有权；不确定 spawn 回答会先回收 worker 再清理记录。真实 sentry 执行面和 arm64 baseline 尚未完成。

字段依据 [OCI Runtime 配置规范](https://github.com/opencontainers/runtime-spec/blob/main/config.md)。
