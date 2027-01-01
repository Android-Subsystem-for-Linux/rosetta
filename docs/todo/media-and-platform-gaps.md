# 剩余真机验证盲区（Agent 上下文）

本文件属于 `docs/todo/`，记录当前已在代码中落地、但受测试设备条件限制，尚待在对应真机上补齐实测数据并回填到 `docs/results/` 的验证项；全部补测完成后按仓库约定删除。

| 盲区项 | 需要验证的内容与验收指标 | 所需条件 |
| --- | --- | --- |
| **蓝牙 / USB DAC 与闭环声学延迟** | 测试蓝牙 A2DP / LE Audio 与 USB-C DAC 路由切换、断连恢复、欠载计数，以及端到端声学环回延迟 | 蓝牙耳机 / USB DAC 设备 |
| **原厂 Vulkan 1.3+ 驱动 Wine E2E 实测** | Honor 20 Pro（`YAL-AL10`，Kirin 980 / Mali-G76，Android 10 / API 29）已借助内置驱动 `builtin:panvk-bifrost`（Vulkan `1.3.368` 零拷贝）完成 DXVK `3.2.1`（`auto` 命中档位 `3`、`d3d9`/`d3d11` `rgba=[51,102,153,255]`）与 VKD3D-Proton `3.2`（`create_hr=0x00000000`）双架构端到端验收；还需要在自带原厂 Vulkan 1.3+ 驱动（不靠内置驱动注入）的设备上复验相同的 `d3d9`/`d3d11`/`d3d12` 链路 | 自带原厂 Vulkan ≥ 1.3 且支持 `storageBuffer{8,16}BitAccess` 等 3.x 必选特性的 Android 真机（如 Adreno 7xx / Immortalis） |
