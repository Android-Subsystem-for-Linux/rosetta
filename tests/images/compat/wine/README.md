# 原生 ARM64 Wine 11 参考镜像与端到端测试

本目录维护原生 ARM64 Wine 11 参考容器镜像，集成了 Hangover Wine `11.16`、Mono `11.3.0`、Gecko `2.47.4`、DXVK（`3.2.1` / `2.7.1` / `1.10.3` 三档自适应）和 VKD3D-Proton `3.2`。该镜像仅用于端到端测试，不会打进 `framework/`、`runtime/` 或 `core.erofs`；配套的 Win32 C 探针与声明式交叉编译的上游 Wine 11.16 `ntdll_test_{x64,x86}.exe`（覆盖 `ntdll:exception`、`ntdll:thread`、`ntdll:wow64`、`ntdll:virtual`）位于 [`tests/wine/`](../../../wine/)，由 `//tests/device -- wine` 在运行期注入 `/opt/asl-wine/tests/`。仿真器设计见[Wine 兼容层](../../../../docs/subsystems/execution/wine-compat.md)，验证流程见[Wine 仿真器验证](../../../../docs/testing/conformance.md#wine-arm64ec--wow64-仿真器验证)。

```sh
# 1. 启动 Docker 隧道并构建参考镜像（构建期 sha256sum 校验全部上游归档）
bazel run --config=rbe_run //devtools/python/cli:devtools -- --device <序列号> docker
docker --context asl build -t rosetta-wine:latest tests/images/compat/wine

# 2. 运行端到端自检（可选 --vulkan-driver 指定 builtin:turnip / builtin:panvk-bifrost 等）
bazel run --config=rbe_run //tests/device -- wine --serial <序列号>
bazel run --config=rbe_run //tests/device -- wine --serial <序列号> --vulkan-driver builtin:panvk-bifrost
```

## 环境变量与升级避坑

- `ASL_WINE_DXVK`：默认 `auto`（根据 `vulkaninfo` 特性自动选择档位 `3` [`3.2.1`]、`2` [`2.7.1`] 或 `1` [`1.10.3`]），也可手动指定 `3` / `2` / `1` / `off`。
- `ASL_WINE_VKD3D`：默认 `auto`（检测到 Vulkan ≥ 1.3 时自动启用，否则自动跳过 `vkd3d_d3d12`），也可手动指定 `on` / `off`。
- `ASL_WINE_OVERLAY_DIR`：按游戏前缀挂载 `x64/*.dll`、`x32/*.dll` 和 `overrides.txt`（每行 `dllname=native,builtin`）。**不要全局预装 D7VK 和 `cnc-ddraw`**，两者都会覆盖 `ddraw.dll`、彼此互斥。
- **`VKD3D_DISABLE_EXTENSIONS=VK_KHR_maintenance7`**：当前固定版本 Hangover `11.16` 的 `winevulkan` 存在已知缺陷（WineHQ Bug 61083 / 上游 Wine MR `!13059`：嵌套 `VkPhysicalDeviceLayeredApiVulkanPropertiesKHR::properties` 未清零，会导致 `vkd3d-proton` 崩溃），因此 `Dockerfile` 显式设置了这一环境变量来规避。**后续升级到已合入 MR `!13059` 的 Hangover 版本后，必须删掉这一项。**
