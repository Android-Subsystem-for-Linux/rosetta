# 上游子模块分支与补丁维护

[文档目录](../README.md) · [第三方依赖](third-party.md) · [asl 执行平台](../subsystems/kernel/asl-platform.md) · [容器引擎](../subsystems/engine/overview.md) · [术语表](../guide/glossary.md)

**`3rdparty/` 中 8 个组织 fork 子模块统一维护 `rosetta` 工作分支，构建期只读，树内仅保留无法在树外实现的最小接入点。** 通用工作流、英文提交风格与 `archive/*` 归档规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)。精确基线提交与逐条补丁以子模块自身 Git 历史为唯一事实源，不在文档中手工抄写易漂移的提交流水账。

```mermaid
flowchart TB
    U["1. 选定上游固定基线（tag 或合并点）"] --> P["2. 按正交主题重放最小树内补丁"]
    P --> D["3. 审计差异并验证 Linux / Android 双平台编译"]
    D --> T["4. 运行统一质量门与真机基线零回退验收"]
```

---

## 当前分支基线总览

随时在仓库根运行以下命令查看任意子模块当前的实时基线与全部树内补丁（将 `<上游基线>` 替换为下表对应提交/tag，例如 `git -C 3rdparty/gvisor log --oneline 6ef94a750..HEAD`）：

```sh
git submodule status
git -C 3rdparty/<子模块名> log --oneline <上游基线>..HEAD
```

| 子模块 | 上游基线 | 为什么必须 fork（核心树内接缝主题） | 严格留在树外的部分 |
|---|---|---|---|
| `3rdparty/gvisor` | `6ef94a750`（`release-20261214.0` `go` 合并点） | 共享 `pkg/hostcompat` Android syscall 回退、`cpuid` Android `auxv` 读取、Kernel 级 binfmt 接缝、`overlay` OCI `.wh.*` 与 dentry 缓存、`hostinet` 可插拔接口/路由与受限 `/proc/net`、进程名/优先级观察者、按需导出 `tmpfs` `memfd` 与 `eventfd` 非阻塞探测、动态 `sysfs`/`NETLINK_KOBJECT_UEVENT`、蓝牙 `RawSockAddr`、`uname` release 覆写、受限窗口 ASLR 钳位、非零偏移 `erofs` 挂载、4 KiB / 16 KiB 双宿主页解耦与 `SendMsg` `MSG_CMSG_CLOEXEC` 兼容 | 执行平台 `platform/asl`（`runtime/sentry/go/`）、`decorfs`（`framework/decorfs/`）、全部虚拟外设扩展；上游 `gofer` 零定制 |
| `3rdparty/moby` | `d47b472234`（`docker-v29.10.1` + 26，containerd `2.4.x`） | Android 普通 App UID 身份与 `linux` 容器平台、嵌入式 `containerd`/BuildKit/checkpoint（禁宿主 `mount`/`runc`/`os/exec` 防 seccomp）、经 embedder 访问合并文件系统、接入 Sentry netstack 与多网络 DNS、绕开受限 `/proc/stat` 的容器统计，以及按 `dev.asl.*` 前缀转发标签至 OCI annotations | 引擎业务层、扁平 L2 网桥、decorfs 解层与 HTTP/2 API 隧道（均在 `runtime/engine/go/`）；Linux 路径保持原样 |
| `3rdparty/buildkit` | `44bd8481a`（`v0.35.1` + 12） | 无宿主 `mount(2)` 的分层快照/导出（`SnapshotFS` / `asl` differ）与 Android 平台/资源采样适配 | 具体解层与容器启动（`runtime/engine/go/`） |
| `3rdparty/platforms` | `v1.0.0-rc.5`（`94edf53`） | `GOOS=android` 下默认容器 OS 设为 `linux` | — |
| `3rdparty/sys` | `mount/v0.3.5`（`8d586cf`） | `GOOS=android` 下禁用 `mount(2)`/`umount2(2)` 防 seccomp 终止 | — |
| `3rdparty/mobileglues` | MobileGlues `2.0.1`（`e341beb`） | `-DMG_NO_PUBLIC_EGL` 隐藏 EGL 分派与 GLX 桩、旧版 GLSL / Qt6 兼容与 32 MiB 持久化缓存、FBO/RBO 补全、热路径/`GL_EXT_buffer_storage` 与原生 Bzlmod 目标 | 客体 EGL/GBM 与打包审计（`guest/graphics/`） |
| `3rdparty/gfxstream` | `google/gfxstream`（`d13e5bf9`） | 外部 `libvulkan.so` 注入与旧系统加载器 `apiVersion` 保真、Android AHB/`DmaBuf` 零拷贝、按客体 `ShareGroup` 隔离宿主 EGL 共享组、Mesa `glcpp` 预处理与硬件压缩纹理直通、2 MiB `virtio-gpu-asg` 与真内核 `sync_file` Out-Fence、GLES 3.2 热路径与 `-Wl,-Bsymbolic-functions` | 无头呈现器、`KmsServer`、`InputHub` 与 `KumquatServer` 编排（`runtime/graphics/rust/server/`） |
| `3rdparty/mesa` | `mesa/mesa`（`a5976c17`） | 客体 Linux virtgpu Vulkan ICD、Wayland/X11 DRI3 WSI（含非 PCI DRM 节点匹配）与 `drm-syncobj`/`sync_file`、`AddressSpaceStream` Dekker 同步、禁用 glibc `initial-exec` TLS 与 `VK_EXT_map_memory_placed`（Wine WoW64） | 客体打包、Zink 切换与符号门禁（`guest/graphics/`） |

---

## 升级流程

### 升级 gVisor

1. 在 `3rdparty/gvisor` 定位目标 release 在 `go` 分支的首个合并点并建分支，按正交主题重放全部树内补丁。
2. 同步 `tools/stateify` 版本与 [remote_deps.MODULE.bazel](../../bazel/overlays/remote_deps.MODULE.bazel) 中的 `@gvisor_upstream_tests` 提交。
3. 运行 `bazel test --build_tests_only //...`、`//app:rosetta_{debug,android_test}` 及完整设备 baseline，经 `upstream-compare` 确认三层零回退；将旧 `rosetta` 分支头推成 `archive/*` tag 后同提交更新主仓指针。

### 升级 Docker Engine 系列

Go 的 `android` 目标同时匹配 `_linux.go`：补丁统一给被替换文件加 `!android` 约束、Android 实现置于 `_android.go`，保持 Linux 上游行为不变。

1. 在 `3rdparty/moby` 基于新 `docker-v*` tag 重放补丁，再按 `moby/go.mod` 要求依次重放 `buildkit`、`platforms` 与 `sys`。
2. 验证 `GOOS=linux` 与 `GOOS=android GOARCH=arm64 CGO_ENABLED=1` 双平台编译。
3. 按需更新根 `go.mod`/`go.sum`（因 `.pb.go` 仅在 Bazel 输出树生成，**禁止**裸跑 `go mod tidy`），通过质量门与设备验收后更新主仓指针。

### 升级图形栈（`mobileglues`、`gfxstream`、`mesa`）

1. 在对应子模块基于上游新提交重放补丁，核对 `bazel/overlays/gfxstream.MODULE.bazel` 与 `mesa_linux_{vulkan,zink}.BUILD.frag` 构建列表。
2. 运行全量质量门（含 `android_elf_audit`、`guest_elf_audit`、`//runtime/graphics/...` 与 `//guest/graphics/...`）及真机 `graphics` 9 项回归门禁，通过后归档旧分支头并更新主仓指针。
