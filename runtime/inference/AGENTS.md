# runtime/inference 模块约定

本文件覆盖宿主硬件加速推理扩展（`runtime/inference/{kotlin/{api,core,qnn,neuropilot},rust}/`）与客体指南镜像（`guest/inference/`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。原生绑定见 [bindings/AGENTS.md](../../bindings/AGENTS.md)，架构见 [docs/subsystems/inference/overview.md](../../docs/subsystems/inference/overview.md)。

## 模块边界与分包隔离

- 零其他 `runtime/*` 兄弟模块或 `//app` 依赖；`kotlin/api` 进 `base`，`kotlin/core`（`InferenceService`：`SharedSingleton`、`idleTimeout = null`）归 `split_inference`（进单体 APK），厂商 NPU 分包 `kotlin/{qnn,neuropilot}` 为纯 Kotlin SPI（`include_in_monolithic = False`，适用 [LICENSE-EXCEPTION](../../LICENSE-EXCEPTION)）。
- 厂商分包按 SPI（`InferenceBackendProvider`/`VirtualTarZstDir`）接入：`qnn` 借 `QnnSkelManifest` + `ByteHook` + `virtual_dir.rs` 按需单条目流式解压 `skel.tar.zst` 至只读密封 `memfd`（零落盘、随 `fclose`/`close` 即时释放，不缓存）；`neuropilot` 缺 `TMPDIR` 时补 `context.cacheDir`。新增厂商分包只需在 `app/packaging.bzl`、`app/BUILD.bazel` 登记分包并在清单声明 `<uses-native-library android:required="false"/>`，无需改动 `rust/` 或 `kotlin/core/`。

## 关键不变量与雷区

- **单进程唯一 `OrtEnv` 与注册名**：`ort 2.0.0-rc.15` `CURRENT_ENV` 为进程级 `OnceLock`，`OrtEngine::ensure_env()` 只构建一次；注册插件 EP 须传完整 `ep_name`（供 `SessionBuilder::with_devices` 匹配选项前缀）。
- **首次硬件探针与 `auto` 回退链**：注册插件 EP 后必须用 4 节点量化 QDQ `UINT8` `MatMul` + `session.disable_cpu_ep_fallback = "1"` 探活（防 ORT 吞掉 `GetCapability` 错误静默退回 CPU）；失败即进程内禁用该 EP，正式会话允许局部 CPU 回退。`auto` 保持「已探活厂商 EP → Android NNAPI → CPU/XNNPACK」顺序。
- **输出零拷贝与多 `Session` 池**：静态对齐 `/dev/shm` 输出经 ORT `IoBinding::bind_output` 零拷贝直写（含无重叠校验），动态/未对齐输出经 `bind_output_to_device` + `write_disjoint` 降为 1 拷贝，输入经 `OrtApi::BindInput` 避隐式克隆；`config.pbtxt` `instance_group.count` 由 `Mutex+Condvar+RAII SessionLease` `SessionPool` 落实真并发（严禁绕过 `&mut self`）。
- **内存归还、防 `SIGBUS`/TOCTOU 与幂等绑定**：空载 30 s 或 `onTrimMemory` 经 `asl_ndk_compat::system::purge_allocator_memory()` 调 Bionic `mallopt` 释放（API 34+ 优先 `M_PURGE_ALL`，其余回退 `M_PURGE`）；`/dev/shm` `memfd` 必施 `F_SEAL_SHRINK` + `MmapRaw`（禁 `MmapMut`/`&[u8]` UB），**`BOOL` `/dev/shm` 输入必须先拷贝出共享页再校验 `0/1` 防 TOCTOU 与 UB**；模型加载逐层 `O_NOFOLLOW`；`bind_container` 持 `bind_mu` 查重防 LMK 竞态误删套接字。强 Linux 单测标 `@platforms//os:linux`。
