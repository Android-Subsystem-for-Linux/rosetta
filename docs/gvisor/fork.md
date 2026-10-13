# gVisor 分支

[文档目录](../README.md) · [systrap 副本](systrap.md) · [hostcompat](hostcompat.md)

`third_party/gvisor` 是 gVisor 的分支,子模块跟踪它的 `rosetta` 分支。分支以 gVisor `go` 分支上某个 release 的合并点为基,上面只放无法在树外实现的接入点。

## 当前基线

| 项目 | 值 |
|---|---|
| 上游 release | `release-20261005.0`(master `97e8e896`) |
| go 分支合并点 | `d1302ad8f` |
| 补丁系列 | 7 个提交,见下表 |
| 上游测试件 | 与基线同一 release,见 [上游测试接入](../development/upstream-tests.md) |

## 补丁系列

按依赖顺序排列,每个提交只做一件事:

| 提交 | 内容 | 为什么在树内 |
|---|---|---|
| `hostcompat: add Android/Linux host syscall compatibility package` | 新包 `pkg/hostcompat`:statx、preadv2/pwritev2、membarrier、mmap_min_addr 的 Android 许可与回退 | 例外:宿主兼容放在树内,树外 FileBackend 与必要树内调用点共用,见 [hostcompat](hostcompat.md) |
| `sentry: route Android-sensitive host calls through hostcompat` | host FD、向量 I/O、内存屏障、mmap_min_addr 及 directfs 大小刷新/恢复调用只替换包前缀 | 这些路径不经 FileBackend；fsgofer 保持上游，FileBackend 已接管的默认分支不再替换 |
| `cpuid: read host auxv and cpuinfo on Android` | Android 上也读取 auxv 与 cpuinfo,guest 才能看到 HWCAP | 上游以 `GOOS != linux` 早退 |
| `mm: only advertise [vsyscall] in maps and smaps on amd64` | arm64 不输出 `[vsyscall]` | 与 Linux 行为对齐 |
| `loader: add a kernel-scoped binary format handler` | Kernel 级的二进制格式处理器接缝 | 具体的 binfmt 实现在树外 |
| `procfs: add the /proc/sys/fs/binfmt_misc mountpoint` | 挂载点 | 同上 |
| `gofer: add an optional file backend` | directfs 文件操作的可选 FileBackend 接缝、必要 guest 属性策略、修改前权限清除、同步错误传播与 nlink=0 保持；缺席时原逻辑 | DB/l2s/DAC 具体实现在树外，见[文件后端](../storage/filesystem/backend.md) |

文件系统补丁按[文件后端接缝](../storage/filesystem/backend.md)维护为一个主题；撤销/收窄旧变更时重做原提交，不追加 revert 或反向补丁。其余六个主题保持独立，不因文件系统重构改写。

LISAFS 的消息、布局、编解码与协商保持上游不变。systrap 平台不在这个分支里修改,它的副本在主仓 `core/`,见 [systrap 副本](systrap.md)。

## 升级到新的 release

1. 在子模块里找到 `go` 分支上首个包含目标 release 的合并点。
2. 以它为基新建分支,按上表顺序逐个 cherry-pick 补丁,解决冲突时保持每个提交的主题不变。
3. 在主仓同步 systrap 副本:

   ```sh
   tools/systrap-sync.sh merge <旧合并点> <新合并点>
   tools/systrap-sync.sh diff | less   # 复核 hosted 偏离没有扩大
   ```

4. 更新 `tests/upstream/fetch_build.sh` 里的 release tag 与 commit,重新构建测试件。
5. 编译 `core`(`GOOS=android GOARCH=arm64`,默认与 `rosetta_mobile_assets` 两种标签),跑完整 baseline,与上一轮通过集合逐项对照。
6. 子模块指针、systrap 副本与测试件版本放在同一个主仓提交里;旧分支在子模块里保留为 `backup/*`。

## 规则

- 新补丁先确认无法在树外实现。能用接口、钩子或树外包解决的,不改树内代码。
- 一个提交一个主题,提交说明用英文、遵循上游风格。撤销或收窄已有补丁时重做该主题提交，不追加反向补丁；不自动推送改写后的历史。
- 不在补丁里顺带格式化或重构上游代码。
- 不修改 systrap 与 LISAFS 的协议。
