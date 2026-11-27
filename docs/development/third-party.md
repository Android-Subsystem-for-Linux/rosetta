# 第三方依赖

[文档目录](../README.md) · [构建](building.md) · [gVisor 分支](../gvisor/fork.md) · [moby、buildkit、platforms、sys 与 arcane 分支](../engine/fork.md)

**构建用到的第三方源码全部是 `third_party/` 下的 git 子模块，构建期不联网下载源码。打过补丁的依赖使用 `Android-Subsystem-for-Linux` 组织里的 fork，工作分支统一为 `rosetta`；没有补丁的直接引用原版上游。** Maven、Go、Cargo、pnpm 与 Bazel 模块由各自的锁文件固定，xta64 的 Debian glibc 包在 Gradle 里固定版本与 SHA-256，它们不属于本页。

## 子模块

| 子模块 | 上游 | 来源 | 基线 | 用途 | 补丁 |
|---|---|---|---|---|---|
| `gvisor` | gvisor/gvisor | fork | `go` 分支上 `release-20261109.0` 的合并点 | Sentry 用户态内核 | [gVisor 分支](../gvisor/fork.md#补丁系列) |
| `moby` | moby/moby | fork | `docker-v29.10.0` | 进程内 dockerd 与 containerd | [moby 补丁](../engine/fork.md#moby-补丁系列) |
| `buildkit` | moby/buildkit | fork | `v0.35.0` | `docker build` | [buildkit 补丁](../engine/fork.md#buildkit-补丁系列) |
| `platforms` | containerd/platforms | fork | `v1.0.0-rc.5` | 镜像平台匹配 | [platforms 补丁](../engine/fork.md#platforms-补丁) |
| `sys` | moby/sys | fork | `mount/v0.3.5` | mount 库（只替换 `moby/sys/mount`） | [sys 补丁](../engine/fork.md#sys-补丁) |
| `arcane` | getarcaneapp/arcane | fork | `v3.1.1` | App 内置的容器管理界面 | [arcane 补丁](../engine/fork.md#arcane-补丁系列) |
| `mobileglues` | MobileGL-Dev/MobileGlues | fork | `97558a69` | winsys 的桌面 GL 前端 | [winsys](../graphics/winsys.md) |
| `box64` | ptitSeb/box64 | 原版 | `v0.4.4` | xta64 的兼容层源码与原版对照 | — |
| `corrosion` | corrosion-rs/corrosion | 原版 | `v0.6` | shim 的 CMake ↔ Cargo 集成 | — |
| `tini` | krallin/tini | 原版 | `v0.19.0` | 静态构建 `docker-init` | — |
| `gfxstream` | google/gfxstream | 原版 | `5c921810` | winsys 的 GLES 客户端与 Android 渲染库 | — |
| `vulkan-headers` | KhronosGroup/Vulkan-Headers | 原版 | `v1.3.275` | 编译 MobileGlues | — |

MobileGlues 的 `rosetta` 分支自带 glslang、SPIRV-Cross、xxhash 与 flat_hash_map 子模块，版本由上游固定。它的 perfetto 子模块只在 `-DPROFILING=ON` 时编译，分支里标为 `update = none`，递归更新时跳过；需要性能剖析时单独执行 `git -C third_party/mobileglues submodule update --init --checkout MobileGlues-cpp/3rdparty/perfetto`。

取得源码：

```sh
git clone --recursive git@github.com:Android-Subsystem-for-Linux/rosetta.git
# 已有仓库
git submodule update --init --recursive
```

## 规则

- 源码依赖一律挂子模块，不在 CMake、Gradle 或 build.rs 里按 URL 下载源码。设备基准的公开语料（coremark、scimark2、7-Zip、SQLite、ntsync 用的 Linux 头文件）不是构建依赖，由 `tools/device` 按 SHA-256 下载到 `tests/build/`。
- 构建只读子模块：中间产物和安装结果写进构建目录，不在子模块里生成文件、安装依赖或打补丁。需要改上游源码时进 fork 的 `rosetta` 分支提交。
- 补丁先确认无法在树外实现：能由调用方注册插件、传配置或实现接口解决的，不改树内代码。
- fork 里一个提交一个主题，提交说明用英文、遵循上游风格；不在补丁里顺带格式化或重构上游代码。撤销或收窄已有补丁时重做该主题的提交，不追加反向补丁。
- 改写已发布的 `rosetta` 分支（rebase 到新基线）前，把旧分支头推成 `archive/rosetta-<日期>` tag，主仓历史引用的提交因此仍可取得。
- 主仓的子模块指针与依赖它的改动（go.mod、生成器版本、测试件版本）放在同一个提交里。

## fork 的提交与推送

子模块的 `origin` 是 HTTPS 地址，推送走 SSH。主仓推送前子模块提交必须已在 fork 上：

```sh
git -C third_party/<名字> push git@github.com:Android-Subsystem-for-Linux/<仓库>.git rosetta
git push --recurse-submodules=check origin main
```

各 fork 的补丁系列与升级步骤见对应页面；新增 fork 时在组织下 `gh repo fork <上游> --org Android-Subsystem-for-Linux`，以固定的上游提交建 `rosetta` 分支，再登记到本页与 `.gitmodules`。
