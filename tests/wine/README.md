# 原生 ARM64 Wine 11 参考镜像与端到端测试

基于 Hangover Wine `11.16` + Mono `11.3.0` + Gecko `2.47.4` + DXVK（`3.2.1` / `2.7.1` / `1.10.3` 三档自适应）+ VKD3D-Proton `3.2` 的参考容器（不进入 `framework/`、`runtime/` 或 `core.erofs`）。仿真器设计见[Wine 兼容层](../../docs/subsystems/execution/wine-compat.md)，验证协议见[Wine 仿真器验证](../../docs/testing/conformance.md#wine-arm64ec--wow64-仿真器验证)。

```sh
# 1. 启动 Docker 隧道并构建参考镜像（构建期 sha256sum 校验全部上游归档）
bazel run --config=rbe_run //devtools/python/cli:devtools -- --device <序列号> docker
docker --context asl build -t rosetta-wine:latest tests/wine

# 2. 运行端到端自检（可选 --vulkan-driver 指定 builtin:turnip / builtin:panvk-bifrost 等）
bazel run --config=rbe_run //tests/device -- wine --serial <序列号>
bazel run --config=rbe_run //tests/device -- wine --serial <序列号> --vulkan-driver builtin:panvk-bifrost
```

## 环境变量与升级避坑

- `ASL_WINE_DXVK`：`auto`（默认，按 `vulkaninfo` 特性自动选档 `3` [`3.2.1`] / `2` [`2.7.1`] / `1` [`1.10.3`]） / `3` / `2` / `1` / `off`。
- `ASL_WINE_VKD3D`：`auto`（默认，Vulkan ≥ 1.3 开启，否则自动跳过 `vkd3d_d3d12`） / `on` / `off`。
- `ASL_WINE_OVERLAY_DIR`：按游戏前缀挂载 `x64/*.dll`、`x32/*.dll` 与 `overrides.txt`（每行 `dllname=native,builtin`）。**D7VK 与 `cnc-ddraw` 不可全局预装**，以免互斥覆盖 `ddraw.dll`。
- **`VKD3D_DISABLE_EXTENSIONS=VK_KHR_maintenance7`**：`Dockerfile` 为规避固定版本 Hangover `11.16` 的 `winevulkan` 已知缺陷（WineHQ Bug 61083 / 上游 Wine MR `!13059`：嵌套 `VkPhysicalDeviceLayeredApiVulkanPropertiesKHR::properties` 未清零导致 `vkd3d-proton` 崩溃）显式设置此项；**升级至包含 MR `!13059` 的 Hangover 后必须移除**。
