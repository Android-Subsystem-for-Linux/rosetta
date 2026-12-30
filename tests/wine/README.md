# 原生 ARM64 Wine 11 参考镜像与端到端测试

基于 Hangover Wine + Mono + Gecko + DXVK + VKD3D-Proton 的参考容器（不进入 `framework/`、`runtime/` 或 `core.erofs`）。仿真器设计见[Wine 兼容层](../../docs/subsystems/execution/wine-compat.md)，验证协议见[Wine 仿真器验证](../../docs/testing/conformance.md#wine-arm64ec--wow64-仿真器验证)。

```sh
# 1. 启动 Docker 隧道并构建参考镜像（构建期 sha256sum 校验全部上游归档）
bazel run --config=rbe_run //devtools/python/cli:devtools -- --device <序列号> docker
docker --context asl build -t rosetta-wine:latest tests/wine

# 2. 运行端到端自检（可选 --vulkan-driver 指定 builtin:turnip / builtin:panvk-bifrost 等）
bazel run --config=rbe_run //tests/device -- wine --serial <序列号>
bazel run --config=rbe_run //tests/device -- wine --serial <序列号> --vulkan-driver builtin:panvk-bifrost
```

常用环境变量覆盖（容器内）：

- `ASL_WINE_DXVK`：`auto`（默认，按 Vulkan 特性自动选档） / `3` / `2` / `1` / `off`
- `ASL_WINE_VKD3D`：`auto`（默认，Vulkan ≥ 1.3 开启） / `on` / `off`
- `ASL_WINE_OVERLAY_DIR`：按游戏挂载 `x64/*.dll`、`x32/*.dll` 与 `overrides.txt`（如 D7VK / `cnc-ddraw`）
