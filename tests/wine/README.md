# 原生 ARM64 Wine 11 参考容器镜像与端到端测试

本目录提供不进入 `framework/`、`runtime/` 与 `core.erofs` 的参考容器镜像与端到端自检，直接补齐 `/mnt/asl/opt/xta64/wine/{asl.xtajit64.dll,asl.xtajit.dll}` 与 `/dev/ntsync` 之上的 Direct3D 8–12 → Vulkan、.NET（Wine Mono）与 MSHTML（Wine Gecko）验证能力。

## 组件矩阵

| 组件 | 固定版本 | 职责与硬件门槛 |
| --- | --- | --- |
| 原生 ARM64 Wine（Hangover） | `11.16`（Ubuntu 26.04 Resolute ARM64） | 仅安装 `hangover-wine_*.deb`（原生编译启用 `/dev/ntsync`），不安装 FEX/Box64；通过 `HODLL64=asl.xtajit64.dll`、`HODLL=asl.xtajit.dll` 与注册表接入 Rosetta `shim` 单层翻译 |
| Wine Mono | `11.3.0`（arm64 归档，内含 `arm64`/`x86_64`/`x86`） | 解压至 `/usr/share/wine/mono/wine-mono-11.3.0/`，提供 .NET Framework 4.x 与 CLR JIT/GC/SEH |
| Wine Gecko | `2.47.4`（`x86_64` + `x86`） | 解压至 `/usr/share/wine/gecko/`，提供 `mshtml.dll` / `xul.dll` 内嵌网页控件 |
| DXVK（主档） | `3.2.1`（含并入上游的 `d3d8.dll` / D8VK） | Vulkan **1.3+** 且具备 3.x 必选扩展/特性（`VK_KHR_maintenance5`/`6`、`VK_KHR_load_store_op_none`、`VK_EXT_robustness2`、`VK_EXT_depth_clip_enable`、`storageBuffer{8,16}BitAccess`、`scalarBlockLayout`、`inlineUniformBlock`、`subgroupSizeControl`、`computeFullSubgroups`、`fragmentStoresAndAtomics`、`shaderInt16`/`8` 与 `maxPushConstantsSize >= 256`） |
| DXVK（1.3 兼容档） | `2.7.1`（含并入上游的 `d3d8.dll` / D8VK） | Vulkan **1.3+** 但不满足 3.x 全部特征位时的自动降档（如 Adreno 619 + Turnip 缺少 `storageBuffer{8,16}BitAccess`） |
| DXVK（1.1–1.2 兼容档） | `1.10.3` | Vulkan **1.1–1.2** 自动降档（不支持 D3D8，且部分 D3D9/11 特性仍受宿主扩展制约） |
| VKD3D-Proton | `3.2` | D3D12 → Vulkan **1.3+**；检测到 Vulkan < 1.3 时自动关闭并跳过 `vkd3d_d3d12` |
| D7VK / `cnc-ddraw` | 按游戏可选叠加 | 不全局预装（避免互斥覆盖 `ddraw.dll`）；通过 `ASL_WINE_OVERLAY_DIR` 按游戏前缀挂载 |

## 构建镜像与运行端到端测试

在设备上运行 `devtools docker` 隧道后直接构建参考镜像（构建期对全部 8 个上游归档执行 `sha256sum -c` 校验）：

```sh
bazel run --config=rbe_run //devtools/python/cli:devtools -- --device <设备序列号> docker
docker --context asl build -t rosetta-wine:latest tests/wine
```

然后通过 `//tests/device -- wine` 注入最新 Bazel 交叉编译的 `smoke_{x64,x86}.exe` 与 `wine_stack_probe_{x64,x86}.exe` 执行完整端到端自检：

```sh
bazel run --config=rbe_run //tests/device -- wine --serial <设备序列号>
```

在原厂驱动低于 Vulkan 1.3 或需要覆盖宿主驱动的设备上，可通过 `--vulkan-driver <规格>` 透传 `dev.asl.graphics.vulkan-driver`，支持 `system`、`builtin:<id>`（如 `builtin:turnip-a7xx`、`builtin:turnip-a8xx`、`builtin:panvk`、`builtin:panvk-bifrost`）、`custom:<hex16>` 或宿主 `.so` 绝对路径：

```sh
bazel run --config=rbe_run //tests/device -- wine --serial <设备序列号> --vulkan-driver builtin:panvk-bifrost
```

## 环境变量覆盖

- `ASL_WINE_DXVK`：`auto`（默认，按 `vulkaninfo` 版本与特征位选择 `3` / `2` / `1` / `off`）、`3`、`2`、`1`、`off`。
- `ASL_WINE_VKD3D`：`auto`（默认，Vulkan ≥ 1.3 开启）、`on`、`off`。
- `ASL_WINE_OVERLAY_DIR`：可选目录，包含 `x64/*.dll`、`x32/*.dll` 与 `overrides.txt`（每行 `dllname=native,builtin`），用于老游戏按需挂载 D7VK 或 `cnc-ddraw`。
- `VKD3D_DISABLE_EXTENSIONS=VK_KHR_maintenance7`：`Dockerfile` 针对固定版本 Hangover `11.16` 的 `winevulkan` 已知缺陷（WineHQ Bug 61083，上游 Wine MR `!13059` 已修复：嵌套 `VkPhysicalDeviceLayeredApiVulkanPropertiesKHR::properties` 未清零导致 `vkd3d-proton` 崩溃）设置该环境变量；升级至包含 MR `!13059` 的 Hangover 后移除。
