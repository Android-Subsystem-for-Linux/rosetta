# 子模块与 fork 约定

本文件约束 `3rdparty/` 下 6 个只读组织 fork 子模块，与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。依赖与升级细则见[第三方依赖](../docs/development/third-party.md)与[子模块补丁](../docs/development/forks.md)。

## 共同规则

- 未 fork 的 C/C++ 库经 `MODULE.bazel` 固定版本归档与就近 `bindings/<lib>/overlay.BUILD.bazel`（或 `bazel/overlays/`）构建，小补丁 Go 依赖统一收敛至 `bazel/patches/`（`go_deps.module_override`），不再新增 `3rdparty/` 子模块；`3rdparty/` 仅留必须维护多主题补丁的组织 fork（工作分支统一 `rosetta`，构建期只读、零写入）。
- 补丁先确认无法在树外实现；保持最小并按正交主题提交；提交用英文、遵循上游风格，不顺带格式化或重构上游代码；收窄或撤销补丁时重做该主题提交，不追加反向补丁；不自动推送改写历史。
- rebase 改写已发布 `rosetta` 分支前，先将旧分支头推成 `archive/*` tag 保留主仓历史可追溯；主仓子模块指针与关联依赖改动放同一提交。

## 各子模块边界

- **gVisor**：以 `go` 分支固定 release 合并点为基；仅保留必须在 gVisor 树内接入的最小接缝（`pkg/hostcompat`、`cpuid`、Kernel 级 binfmt 接缝、`overlay` `.wh.*`/dentry 缓存、`hostinet` 可插拔接口/路由、动态 `sysfs` 与 `NETLINK_KOBJECT_UEVENT`、4/16 KiB 双宿主页解耦等，详见 [docs/development/forks.md](../docs/development/forks.md)）；`platform/asl`、`decorfs` 与虚拟外设实现全部放树外。Gofer/LISAFS 保持上游原样，不作 decorfs 回退。`platform/asl` 规则见 [runtime/sentry/AGENTS.md](../runtime/sentry/AGENTS.md#platformasl-执行平台)。
- **Docker Engine 系列（`moby`、`buildkit`）**：补丁仅限 Android 无 root/`chown`/`mount`/shim 差异；Android 专属代码放 `_android.go` 或 `android` 标签，被替换文件加 `!android`，Linux 行为保持原样。`containerd/platforms` 与 `moby/sys/mount` 的极小 Android 补丁放在 `bazel/patches/` 经 `go_deps.module_override` 注入。
- **图形栈（`mobileglues`、`gfxstream`、`mesa`）**：补丁仅保留 NDK 交叉编译、virtio-gpu-asg 通道、硬件压缩纹理与桌面合成器必需改动，不混入 App 业务逻辑；三者的构建叠加层统一外置在 `bazel/overlays/`（由 `bazel/rules/submodules.bzl` 挂载），其中 `mobileglues` 与 `mesa` 树内不保留 Bazel 构建文件，`gfxstream` 外置 `MODULE.bazel` 叠加层；参见 [runtime/graphics/AGENTS.md](../runtime/graphics/AGENTS.md)。
