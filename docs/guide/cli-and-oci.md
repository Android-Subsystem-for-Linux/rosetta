# 进阶：直接使用 `devtools runsc`、OCI Bundle 与 x86 / Wine

[文档目录](../README.md) · [快速上手](running.md) · [能力标签字典](labels.md) · [DevTools CLI 参考](../subsystems/devtools/overview.md) · [排查问题](troubleshooting.md)

**如果想跳过 Docker Engine，直接运行自备的 Linux rootfs，可以用电脑端 Fat APE 工具里的 `devtools runsc` 子命令执行标准 OCI bundle。** Fat APE 的提取方式见[快速上手](running.md#3-可选从电脑用标准-docker-cli-操控手机)。

---

## 使用 `devtools runsc`

把自备 rootfs 解压到 App 数据目录（调试包可以通过 `run-as` 写入；release 包由调用方 App 准备）：

```sh
adb -s "$DEVICE_SERIAL" push rootfs.tar /data/local/tmp/rosetta-rootfs.tar
adb -s "$DEVICE_SERIAL" shell "run-as com.github.asl.rosetta sh -c 'mkdir -p files/rootfs && tar -xf /data/local/tmp/rosetta-rootfs.tar -C files/rootfs'"
adb -s "$DEVICE_SERIAL" shell rm /data/local/tmp/rosetta-rootfs.tar
```

在电脑上准备好 `bundle/config.json` 后，就可以直接运行和管理容器（完整子命令列表见 [DevTools CLI 概览](../subsystems/devtools/overview.md#runsc-命令参考)）：

```sh
./devtools --device "$DEVICE_SERIAL" runsc run --bundle ./bundle demo
./devtools --device "$DEVICE_SERIAL" runsc exec demo -- /bin/ls /
./devtools --device "$DEVICE_SERIAL" runsc checkpoint --leave-running --image-path /data/user/0/com.github.asl.rosetta/files/checkpoints/demo demo
```

---

## 写 OCI bundle

**bundle** 放在电脑（宿主机）上，**rootfs** 放在 Android 设备上：其中 `process.args`、`cwd` 和挂载 `destination` 写的是容器内路径，而 `root.path` 和 bind 挂载的 `source` 写的是 Android 设备上的实际路径：

```json
{
  "ociVersion": "1.3.0",
  "process": {
    "args": ["/bin/sh", "-c", "uname -m; echo hello"],
    "env": ["PATH=/usr/sbin:/usr/bin:/sbin:/bin"],
    "cwd": "/"
  },
  "root": {"path": "/data/user/0/com.github.asl.rosetta/files/rootfs"},
  "mounts": [
    {"destination": "/proc", "type": "proc"},
    {"destination": "/tmp", "type": "tmpfs"},
    {"destination": "/dev", "type": "devtmpfs"}
  ]
}
```

在 `config.json` 的 `annotations` 字段中，可以按需声明[能力标签字典](labels.md)里的 `dev.asl.*` 开关。

---

## 运行 x86 / x86_64 与原生 ARM64 Wine

- **Linux x86 / x86_64**：直接拉取 `linux/386` 或 `linux/amd64` 镜像，或者把 `i386`/`x86_64` ELF 放进 rootfs，Sentry 会自动通过 `xta64`（Box64/Box32）和 `shim` 单层翻译执行。`core.erofs` 已随镜像附带上游 Box64 预编译的 `/mnt/asl/opt/xta64/{x64lib,x86lib}` 作为兜底运行库，搜索优先级严格为 **`LD_LIBRARY_PATH` > `BOX64_LD_LIBRARY_PATH` > 容器自有库目录 > `/mnt/asl/opt/xta64/{x64lib,x86lib}`**；如果应用自带私有动态库且未被 Box64 包装，放进 rootfs 并按需设置 `BOX64_LD_LIBRARY_PATH` 即可。常用环境变量：
  - `BOX64_AVX`：默认 `2`（启用全量 AVX2/FMA 与信号 YMM 现场保存，可由 `box64rc` 按应用覆写）；设为 `1` 时经 `EXECUTION_CPU_DISABLE_AVX2` 仅广告 AVX1/F16C/XSAVE 并关闭 AVX2/FMA；设为 `0` 时经 `EXECUTION_CPU_DISABLE_AVX` 禁用全部 AVX/XSAVE 特性门控（`/proc/cpuinfo` 与 `shim` `CPUID` 同步对齐，能力边界见[x86 / x64 前端](../subsystems/execution/x64-frontend.md#系统与-x87fp-状态指令)）；
  - `BOX64_DYNAREC_STRONGMEM`：`0`（默认 `Relaxed`）、`1`（`StoreRelease`）、`2`（`ScalarTso`）、`3`（`Full`），用于为依赖 x86 TSO 的多线程程序按需提升内存序；
  - `BOX64_DYNAREC_FASTNAN` / `BOX64_DYNAREC_FASTROUND`：浮点 NaN 与舍入快速/精确开关。
- **原生 ARM64 Wine 10/11**：容器内直接加载 `/mnt/asl/opt/xta64/wine/asl.xtajit64.dll`（ARM64EC）和 `asl.xtajit.dll`（WoW64），并配合内置的 `/dev/ntsync` 运行 Windows 程序；参考镜像见 [`tests/images/compat/wine/README.md`](../../tests/images/compat/wine/README.md)。常用环境变量（由 DLL 直接从 Windows PEB 环境块解析，**非法值直接以 `STATUS_INVALID_PARAMETER` 失败，不做静默回退**）：
  - `ASL_XTA64_TSO`：`0..3`（对应 `Relaxed` / `StoreRelease` / `ScalarTso` / `Full`）；未设置时按宿主 `FEAT_LRCPC` 自动选择 `2`（ARMv8.3+）或 `1`；
  - `ASL_XTA64_DISABLE_AVX`：`0`（默认）或 `1`（关闭 `PF_AVX`/`PF_AVX2`/`PF_XSAVE_ENABLED` 与 `CPU_FEATURE_XSAVE` 广告）。

能力边界详见[x86 / x64 兼容层](../subsystems/execution/x64-compat.md)与[Wine 仿真器](../subsystems/execution/wine-compat.md)。
