# 快速上手与日常运行

[文档目录](../README.md) · [能力标签字典](labels.md) · [进阶 CLI 与 OCI](cli-and-oci.md) · [排查问题](troubleshooting.md) · [术语表](glossary.md)

**本页带你用最短路径在 Android 手机上安装 Rosetta，并通过手机 App 或宿主机 `docker` CLI 运行 Linux 容器与原生桌面。** 完整 `dev.asl.*` 标签参考见[能力标签字典](labels.md)，脱离 Docker 直接使用 `devtools runsc` 与 OCI bundle 见[进阶 CLI 与 OCI](cli-and-oci.md)。

```mermaid
flowchart LR
    Step1["1. 安装 APK 并打开 Rosetta"] --> Step2["2. 手机内直接拉镜像、跑容器与开桌面"]
    Step2 -.->|"可选：电脑操控"| Step3["3. 提取 Fat APE → docker --context asl"]
```

---

## 1. 安装与快速启动

### 设备与环境要求

| 项目 | 要求 |
|---|---|
| Android 设备 | arm64、Android 10（API 29）及以上，开箱支持 4 KiB 与 16 KiB 内核（已测范围见[验收结果](../results/acceptance.md)） |
| 手机端独立使用 | **零 Root、零 KVM、免 ADB、免开发者模式「停用子进程限制」** |
| 宿主机（可选） | macOS / Linux / Windows（x86_64 或 arm64）+ `adb`；自行从源码编译见[构建指南](../development/building.md#环境) |

### 从源码一键安装（开发者路径）

```sh
adb devices -l
DEVICE_SERIAL=<设备序列号>

# 安装单体包（可选加 --release）
bazel run --config=local //tests/device -- install --serial "$DEVICE_SERIAL"
# 可选：按需仅装 base + 指定分包（全部 13 项可选分包名：graphics,graphics_turnip,graphics_panvk,graphics_radv,audio,codec,camera,bluetooth,tpm,inference,inference_qnn,inference_neuropilot,devtools）
# bazel run --config=local //tests/device -- install --splits --features=graphics,audio --serial "$DEVICE_SERIAL"
adb -s "$DEVICE_SERIAL" shell am start -n com.github.asl.rosetta/.MainShellActivity
```

> 覆盖安装会重启应用并终止现有容器；首次安装后请打开一次 App 主界面以建立前台服务条件。

---

## 2. 在手机 App 中使用

打开 Rosetta 后，App 并行启动内置 Docker Engine 与独立 `:webui` 宿主原生管理界面并自动免密登录：

- 在「镜像」拉取 ARM64 / x86_64 镜像，在「容器」创建、启停、查看日志与打开交互终端；
- 在容器面板可直接切换显示、音频、硬件编解码与摄像头开关（底层对应[能力标签字典](labels.md)中的 `dev.asl.*` 标签）；开启显示后点击「打开显示器」进入全屏虚拟显示器；
- 首次停留 3 秒后如有未授运行期权限会弹出只读状态总览，拒绝任一权限不影响普通容器运行，随时可在「设置 → 应用与模块」调整应用权限与查看已安装分包；
- 点击底部状态栏「引擎」可进入「设置 → 容器引擎」配置 `daemon.json` 镜像源与诊断仓库连通性，在「设置 → 图形与驱动」管理全局 Vulkan 驱动。

---

## 3. 可选：从电脑用标准 Docker CLI 操控手机

全量单包或 `split_devtools` 内置跨平台单文件 **Fat APE**（同一文件兼容 macOS / Linux / Windows 与 x86_64 / aarch64），无需在电脑编译即可直接提取：

```sh
adb -s "$DEVICE_SERIAL" shell -T content read \
  --uri content://com.github.asl.rosetta.devtools/host/devtools > devtools.new
chmod +x devtools.new && ./devtools.new runsc --version && mv devtools.new devtools
./devtools --device "$DEVICE_SERIAL" docker
```

> Windows 请保存为 `devtools.exe` 并保留 `shell -T` 防止 stderr 混入；完整 Provider 路由可查 `content://com.github.asl.rosetta.devtools/help`。

保持隧道运行，另开终端即可通过 `asl` context 使用原版 `docker` 与 `docker compose`：

```sh
# 1. 运行原生 ARM64 与单层转译的 x86_64 容器
docker --context asl run --rm alpine uname -m
docker --context asl run --rm --platform linux/amd64 alpine uname -m

# 2. 启动仓库内置的 Phosh（或 tests/desktop/plasma-mobile）原生 Wayland 桌面
docker --context asl build -t rosetta-phosh:trixie tests/desktop/phosh
docker --context asl run -d --name rosetta-desktop rosetta-phosh:trixie
./devtools --device "$DEVICE_SERIAL" display open rosetta-desktop

# 3. 容器内用原版 NVIDIA Triton 客户端直调宿主 NPU 加速推理
docker --context asl run --rm --label dev.asl.inference=true python:3.12-slim sh -c '
  pip install -q "tritonclient[grpc]" && python3 -c "
import tritonclient.grpc as g
c = g.InferenceServerClient(url=\"unix:///mnt/asl/run/inference/grpc.sock\")
print(c.is_server_live(), c.get_server_metadata(as_json=True))
"'
```

下一步：按需组合硬件外设见[能力标签字典](labels.md)，脱离 Docker 直接运行 OCI rootfs 或 Wine 载荷见[进阶 CLI 与 OCI](cli-and-oci.md)，遇到异常见[排查问题](troubleshooting.md)。
