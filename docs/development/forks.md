# 上游子模块分支与补丁维护

[文档目录](../README.md) · [第三方依赖](third-party.md) · [asl 执行平台](../subsystems/kernel/asl-platform.md) · [容器引擎](../subsystems/engine/overview.md) · [术语表](../guide/glossary.md)

**`3rdparty/` 下的 6 个子模块都是本组织 fork 出来的上游仓库，统一维护在 `rosetta` 分支上，构建期间只读。** 为了降低升级和 rebase 成本，子模块树内只保留“外部无法接进去”的最小改动；凡是能在树外实现的功能，一律留在主仓；仅有几十行单主题改动的第三方 Go 模块（如 `containerd/platforms`、`moby/sys/mount`）直接以 `bazel/patches/` + `go_deps.module_override` 维护（详见[第三方依赖](third-party.md#树外第三方补丁台账bazelpatches)）。通用工作流、英文提交风格与 `archive/*` 归档规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)。精确基线提交和逐条补丁以各子模块自己的 Git 历史为准，本文不手工抄写容易过时的流水账。

```mermaid
flowchart TB
    U["1. 选定上游固定基线（tag 或合并点）"] --> P["2. 按正交主题重放最小树内补丁"]
    P --> D["3. 审计差异并验证 Linux / Android 双平台编译"]
    D --> T["4. 运行统一质量门与真机基线零回退验收"]
```

---

## 当前分支基线总览

随时在仓库根目录运行下面两条命令，就能查看任意子模块当前的实时基线和全部树内补丁（把 `<上游基线>` 换成下表对应的提交或 tag，例如 `git -C 3rdparty/gvisor log --oneline 6ef94a750..HEAD`）：

```sh
git submodule status
git -C 3rdparty/<子模块名> log --oneline <上游基线>..HEAD
```

| 子模块 | 上游基线 | 为什么必须 fork（留在树内的最小改动） | 严格留在树外的部分 |
|---|---|---|---|
| `3rdparty/gvisor` | `6ef94a750`（`release-20261214.0` `go` 合并点） | 共享 `pkg/hostcompat` Android syscall 回退；`cpuid` 读取 Android `auxv`；Kernel 级 binfmt 接缝；`overlay` 支持 OCI `.wh.*` 与 dentry 缓存；`hostinet` 可插拔接口/路由与受限 `/proc/net` 兼容；进程名与优先级观察者；按需导出 `tmpfs` `memfd`；动态 `sysfs`（含 `WithRestoreCustomSysfs` 通用保存/恢复重绑）与 `NETLINK_KOBJECT_UEVENT`；蓝牙 `RawSockAddr`；`uname` release 覆写；受限地址窗口 ASLR 钳位；非零偏移 `erofs` 挂载；4 KiB / 16 KiB 双宿主页解耦；`SendMsg` 兼容过滤 `MSG_CMSG_CLOEXEC` | 执行平台 `platform/asl`（`runtime/sentry/go/`）、`decorfs`（`framework/decorfs/`）、全部虚拟外设扩展、PulseAudio `fdsem` 非阻塞补丁（`bazel/patches/`）；上游 `gofer` 零定制 |
| `3rdparty/moby` | `d47b472234`（`docker-v29.10.1` + 26，containerd `2.4.x`） | 适配 Android 普通 App UID 身份与 `linux` 容器平台；内嵌 `containerd`/BuildKit/checkpoint（禁用宿主 `mount`/`runc`/`os/exec`，保留 OCI 原生 `/dev/shm` tmpfs 并由 Sentry 按需跨容器共享）；通过 embedder 访问合并与运行中容器文件系统（含运行中 `/etc/passwd` 读取）；接入 Sentry netstack 与带超时/取消和清理的多网络 DNS（零修改上游 `drivers/{bridge,overlay,ipvlan,macvlan}`）；绕开受限 `/proc/stat` 获取容器统计（含 `runtime.NumCPU()` 回退）；把 `dev.asl.*` 前缀标签转发为 OCI annotations | 引擎业务层、扁平 L2 网桥、decorfs 解层与 HTTP/2 API 隧道（都在 `runtime/engine/go/`）；`containerd/platforms` 与 `moby/sys/mount` 补丁在 `bazel/patches/`；Linux 原生路径保持原样 |
| `3rdparty/buildkit` | `44bd8481a`（`v0.35.1` + 12） | 在不调用宿主 `mount(2)` 的前提下实现分层快照、内容哈希与多层级导出（`SnapshotFS`、`MountReader.OpenFS` 与 `asl` differ）；通过同步 `util/system` `Chown`/`RemoveAll` 钩子将非 root secret/SSH/source 挂载的属主写入 `decorfs` 并清零销毁 secret；适配 Android 平台与资源采样 | 具体解层、`decorfs` 属主与容器启动（`runtime/engine/go/`） |
| `3rdparty/mobileglues` | MobileGlues `2.0.1`（`e341beb`） | 用 `-DMG_NO_PUBLIC_EGL` 隐藏公共 EGL 分派与 GLX 桩；兼容旧版 GLSL 与 Qt6，提供 `glsl_cache.v2` 32 MiB 持久化缓存与 GLSL 分析降级；补全 FBO/RBO；优化热路径与 `GL_EXT_buffer_storage` | 客体 EGL/GBM、打包审计（`guest/graphics/`）与 Bazel 构建叠加层（`bazel/overlays/mobileglues.BUILD.bazel`） |
| `3rdparty/gfxstream` | `google/gfxstream`（`d13e5bf9`） | 支持注入外部 `libvulkan.so` 并在旧系统加载器下保留真实 `apiVersion`；Android AHB / `DmaBuf` 零拷贝；按客体 `ShareGroup` 隔离宿主 EGL 共享组；接入 Mesa `glcpp` 预处理与硬件压缩纹理直通；2 MiB `virtio-gpu-asg` 环与真内核 `sync_file` Out-Fence；优化 GLES 3.2 热路径并加 `-Wl,-Bsymbolic-functions` | 无头呈现器、`KmsServer`、`InputHub` 与 `KumquatServer` 编排（`runtime/graphics/rust/server/`） |
| `3rdparty/mesa` | `mesa/mesa`（`a5976c17`） | 客体 Linux virtgpu Vulkan ICD；Wayland 与 X11 DRI3 WSI（支持按设备号匹配非 PCI DRM 节点）及 `drm-syncobj`/`sync_file`；`AddressSpaceStream` 的 Dekker 内存屏障同步；禁用 glibc `initial-exec` TLS；支持 `VK_EXT_map_memory_placed`（供 Wine WoW64 使用） | 客体打包、Zink 切换、符号门禁（`guest/graphics/`）与 `bazel/overlays/mesa_{glcpp,linux_vulkan,linux_zink}.BUILD.frag` |

---

## 升级流程

### 升级 gVisor

1. 在 `3rdparty/gvisor` 找到目标 release 在 `go` 分支上的首个合并点并切出新分支，按正交主题逐一重放树内补丁。
2. 同步升级 `tools/stateify` 版本，以及 [remote_deps.MODULE.bazel](../../bazel/overlays/remote_deps.MODULE.bazel) 中的 `@gvisor_upstream_tests` 提交。
3. 运行 `bazel test --build_tests_only //...`、`//app:rosetta_{debug,android_test}` 与完整设备 baseline，再用 `upstream-compare` 确认三层零回退。验证通过后，把旧 `rosetta` 分支头推成 `archive/*` tag，再在同一次提交里更新主仓的子模块指针。

### 升级 Docker Engine 系列

Go 编译 `android` 目标时会自动包含 `_linux.go` 后缀的文件。因此打补丁时，统一给被替换的原文件加上 `!android` 构建约束，把 Android 专用实现放在 `_android.go` 后缀文件中，保证上游 Linux 行为不变。

1. 先在 `3rdparty/moby` 基于新的 `docker-v*` tag 重放补丁，再按 `moby/go.mod` 要求的版本重放 `3rdparty/buildkit`，并按需同步 `bazel/patches/{containerd_platforms_android_default_os,moby_sys_mount_android}.patch`。
2. 同时验证 `GOOS=linux` 与 `GOOS=android GOARCH=arm64 CGO_ENABLED=1` 两个平台的编译都能通过。
3. 按需更新仓库根目录的 `go.mod` 和 `go.sum`——注意 `.pb.go` 只在 Bazel 输出树里生成，裸跑 `go mod tidy` 会找不到生成文件并破坏依赖，因此**禁止**直接运行 `go mod tidy`。通过质量门与设备验收后更新主仓指针。

### 升级图形栈（`mobileglues`、`gfxstream`、`mesa`）

1. 在对应子模块基于上游新提交重放补丁，核对 `bazel/overlays/mobileglues.BUILD.bazel`、`bazel/overlays/gfxstream.MODULE.bazel` 和 `mesa_{glcpp,linux_vulkan,linux_zink}.BUILD.frag` 中的文件列表。
2. 运行全量质量门（包含 `android_elf_audit`、`guest_elf_audit`、`//runtime/graphics/...` 与 `//guest/graphics/...`）以及真机 `graphics` 9 项回归门禁，全部通过后归档旧分支头并更新主仓指针。
