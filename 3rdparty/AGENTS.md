# 子模块与 fork 的约定

本文件约束 `3rdparty/` 下的子模块，与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。子模块清单、来源、基线与推送方式见[第三方依赖](../docs/development/third-party.md)。

## 共同规则

- 未经过 fork 的 C/C++ 库优先经 `MODULE.bazel` 的固定版本 `http_archive` 与 `bazel/overlays/` 构建定义集成，不再新增 `3rdparty/` 子模块；`3rdparty/` 仅保留打过补丁的组织 fork（工作分支统一为 `rosetta`）以及需要完整源码树的上游项目（保持只读，构建期绝不写入）。
- 补丁先确认无法在树外实现：能由调用方注册插件、传配置或实现接口解决的，不改树内代码。补丁保持最小，按主题分别提交。
- 子模块里的提交用英文、遵循上游风格；不在补丁里顺带格式化或重构上游代码。撤销或收窄已有补丁时重做该主题的提交，不追加反向补丁；不自动推送改写后的历史。
- 改写已发布的 `rosetta` 分支（rebase 到新基线）前，把旧分支头推成 `archive/*` tag，主仓历史引用的提交因此仍可取得。主仓的子模块指针与依赖它的改动（go.mod、生成器版本、测试件版本）放在同一个提交里。

## gVisor

- 以 gVisor `go` 分支上最新 release 的合并点为基，在子模块的 `rosetta` 分支上维护补丁。能在树外实现的（binfmt、xattr/元数据等）放在树外。
- 宿主兼容包 `pkg/hostcompat` 是例外：放在树内，调用点只替换包前缀。
- 上游 Gofer/LISAFS 包保持上游原样，不作为产品文件路径或 decorfs 回退；decorfs 在树外直接实现 VFS。
- systrap 平台不在分支里修改，它的副本在主仓 `runtime/core/sentry/`，规则见 [runtime/core/AGENTS.md](../runtime/core/AGENTS.md#systrap)。
- 升级流程见 [docs/development/forks.md](../docs/development/forks.md#升级-gvisor)。

## Docker Engine 系列与 Arcane

- moby、buildkit、platforms、sys 的补丁只放 Android 应用做不到的地方：没有 root、不能 chown、不能 mount、不能起 shim 进程。Linux 上的行为保持上游原样。
- Android 专属代码只进 `_android.go` 文件或 `android` 构建标签；被替换的 Linux 实现加 `!android`，调用点不感知平台。
- 补丁系列与升级步骤见 [docs/development/forks.md](../docs/development/forks.md#docker-engine-系列与-arcane-补丁)。
