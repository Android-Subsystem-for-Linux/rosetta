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

- **Linux x86 / x86_64**：直接拉取 `linux/386` 或 `linux/amd64` 镜像，或者把 `i386`/`x86_64` ELF 放进 rootfs，Sentry 会自动通过 `xta64`（Box64/Box32）和 `shim` 单层翻译执行。如果应用自带的私有动态库没被 Box64 包装，把它放进 rootfs，并按需设置指向容器内路径的 `BOX64_LD_LIBRARY_PATH`。
- **原生 ARM64 Wine 10/11**：容器内直接加载 `/mnt/asl/opt/xta64/wine/asl.xtajit64.dll`（ARM64EC）和 `asl.xtajit.dll`（WoW64），并配合内置的 `/dev/ntsync` 运行 Windows 程序；参考镜像见 [`tests/images/compat/wine/README.md`](../../tests/images/compat/wine/README.md)。能力边界详见[x86 / x64 兼容层](../subsystems/execution/x64-compat.md)与[Wine 仿真器](../subsystems/execution/wine-compat.md)。
