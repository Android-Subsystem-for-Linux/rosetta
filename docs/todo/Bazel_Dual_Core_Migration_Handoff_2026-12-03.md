# Rosetta 双核构建系统重构与目录重组：完整交接文档（2026-12-03）

> 本文档写给另一台机器上接力本任务的代理，包含**用户已批准的终态架构、全部硬性约束、已完成阶段（Phase 0 / Phase 1）详情、已踩坑及解法、以及 Phase 2～6 的逐文件实施蓝图与验收标准**。按 `AGENTS.md` §6 规定，本任务全部完成并推送后删除本文档。

---

## 0. 用户硬指令与当前最高优先级

1. **最终交付要求（用户原话）**：
   - `做完构建链重构你直接push，设备的baseline，我来触发`
   - 也就是说：完成 Phase 2～6 全部代码、CI、文档与 `AGENTS.md` 同步，确保宿主机全部质量门（`bazel test //...`、`android/gradlew -p android qualityCheck --warning-mode fail`、`android/gradlew -p android :app:assembleDebug :app:assembleDebugAndroidTest`、连续两次构建零重做、工作树与全部子模块 100% 干净）通过后**直接 `git push`**；真机设备 baseline（ARM64 gVisor / Box64 等）留给用户自己触发。
2. **外部依赖单一来源铁律（用户严厉要求，不可违背）**：
   - 凡 Android NDK/SDK、只读 `3rdparty/` 子模块或核心 Bzlmod 规则已提供的工具链/库，**严禁以任何形式引入第二份**。
   - 每次修改 `MODULE.bazel` 必须检查 `bazel mod graph` 并确保 `//bazel/lint:no_duplicate_deps` 全绿。
   - 已根治并禁止回归的 **11 项重复依赖**：
     1. **LLVM/Clang/LLD/libclang/clang-format**：禁止 `toolchains_llvm` 与 `llvm-project`（含 `rules_rust_bindgen` 传递拉入的 `llvm-project@17`）；100% 复用本地 Android NDK 30 内置 LLVM 21。
     2. **Python 3**：禁止 `rules_python` 的 `python.toolchain(...)` 独立下载；100% 复用本地 NDK 30 内置 Python 3.11.4（已注册为 `@rosetta_ndk_tools//:toolchain_python*`）。
     3. **CMake / Ninja / Make / M4 / Autotools**：禁止 `rules_foreign_cc`；主产物构建彻底零 CMake（Box64、MobileGlues 全量原生 Bazel `cc_library`）；PulseAudio 17.0 用 ~70 行直调规则 `bazel/rules/meson_build.bzl` 驱动 BCR `meson@1.12.1` + BCR `pkgconf@3.0.11` + Android SDK 已有 `ninja`（`@rosetta_ndk_tools//:sdk_ninja`）+ NDK Python 3.11.4；`tools/device/box64.go` 复用 `@rosetta_ndk_tools//:sdk_cmake` / `:sdk_ctest`。
     4. **`vulkan-headers`**：禁止 BCR `vulkan_headers`；MobileGlues 直接复用 `3rdparty/gfxstream/third_party/vulkan:gfxstream_vulkan_headers`（子模块自带 Vulkan `1.4.363`）。
     5. **`rules_android_ndk` / `@androidndk`**：禁止；全仓唯一 NDK 仓库为 `@rosetta_ndk_tools`。
     6. **Node.js**：唯一固定 **Node `26.14.0`**（6 平台 SHA-256 在 `MODULE.bazel`），`host/devtools` 与 `guest/arcane` 共用。
     7. **`buf`**：仅保留 `rules_buf`（`v1.75.0`），已从 `host/devtools/package.json` & `pnpm-lock.yaml` 删除 `@bufbuild/buf` 并写入 `no_duplicate_deps.py`。
     8. **`esbuild` & `aspect_rules_ts`**：禁止 `aspect_rules_esbuild` 与 `aspect_rules_ts`；`host/devtools` 经 `aspect_rules_js` 直接运行 `package.json` 锁定的 `esbuild` 与 `tsc`。
     9. **`protoc`**：Rust 侧全部改用 `@protobuf//:protoc`（`.bazelrc` 已加 `common --@protobuf//bazel/toolchains:prefer_prebuilt_protoc`），Phase 2–3 从 `Cargo.toml`/`Cargo.lock` 彻底删除 `protoc-bin-vendored` 并加入 `no_duplicate_deps.py` 禁令；Gradle `android/proto` 保留 Maven `protoc:4.36.2` 匹配 `protobuf-java:4.36.2`。
     10. **`bindgen`**：统一用 `Cargo.lock` 里的 `bindgen 0.73`（通过 `cargo_build_script` 注入 `@rosetta_ndk_tools//:libclang` + `:clang`），禁止 `rules_rust_bindgen`。
     11. **`rules_oci` / `crane` / `regctl`**：已移除 `rules_oci`，改用纯 Python `bazel/rules/oci_image.{bzl,py}`（零额外二进制下载，输出 100% 确定性 OCI tar + `ui-image.json`），已加入 `no_duplicate_deps.py`。
3. **其他已获用户明确批准的约束变更**：
   - **已放开 `xta64/AGENTS.md:5`**（“Box64 源码清单/宏/链接设置只由其 CMakeLists 维护”）：允许在 `bazel/overlays/box64.BUILD.bazel` 原生维护 Box64 `mainobj` 源码清单，同时保持 `3rdparty/box64` 子模块 100% 只读；Phase 6 同步更新 `xta64/AGENTS.md`。
   - **彻底移除 Zig**：不要保留 Zig、不要为了旧 bench 锁定旧版 glibc；升级所有 bench 到 NDK LLVM + 最新 Debian sysroot（`@musl_arm64_sysroot` / `@x86_64_guest_sysroot` / `@winsys_guest_sysroot`），用户后面自行重跑 bench。
   - **可下载二进制一律不进 Git LFS**：`busybox-aarch64` 已迁出 LFS 改由 `@guest_busybox` 提供；LFS 仅保留 5 项本仓库原创设计素材（4 张 `docs/design/mascot-*.png` + `mascot_splash_vector.xml`）。
   - **子模块 100% 只读**：绝不向 `3rdparty/*` 写入任何文件、生成物或补丁；`.bazelignore` 已整目录忽略 `3rdparty`。
   - **提交规范**：遵守 `AGENTS.md` §2（中文标题 `范围: 做了什么`，正文写清原因/改动/验证/修改范围，末尾附 `Co-Authored-By: <实际模型名称> <署名邮箱>`；每完成一个 Phase 单独提交）。

---

## 1. 目标终态架构总览

### 1.1 双核边界
- **下层（单一根 Bazel 8.4.2 Bzlmod Workspace）**：构建全部非 Android/原生/Go/Rust/TS/客体/宿主/工具/测试（`bazel/`、`contracts/`、`runtime/`、`guest/`、`host/`、`tools/`、`tests/`），通过唯一聚合目标 `//bazel/bundle:android` 与 `//bazel/bundle:android_test` 交付给上层。
- **上层（纯 Gradle/AGP Workspace，Phase 5 收口进 `android/`）**：仅含 10 个纯 Android/JVM 模块（`app`、`arch`、`core`[吸收 `:shim`]、`audiosys`、`displaysys`、`devtools`、`proto`、`uds`、`ksp`、`annotations`）与 ~350 行极薄 `android/build-logic/`。
- **交接面**：根任务 `:syncNativeBundleDebug` / `:syncNativeBundleRelease`（挂载 `BuildService(maxParallelUsages = 1)` `BazelBuildLock`）单次调用 `bazel build` 并按 SHA-256 增量同步（内容不变不改时间戳）到 `build/native-bundle/<variant>/`，经 consumable `Configuration`（`bazelNativeBundleDebug` / `bazelNativeBundleRelease`）由各模块本地 `GeneratedDirectory` 挂载到 `variant.sources.{jniLibs,java,kotlin,assets}`。

### 1.2 最终交付目录布局（`build/native-bundle/<variant>/`）
```text
core/
  jniLibs/arm64-v8a/{libgojni.so, libshim.so}                                 # Phase 3
  java/com/github/rosetta/core/gobind/...                                    # Phase 3
  kotlin/com/github/rosetta/shim/...                                         # Phase 3 (原 :shim 并入 :core)
  proguard/gobind-consumer.pro                                               # Phase 3
  assets/mnt/{mainfest.json, files/{sysroot/..., xta64/..., docker/{docker-init, licenses/tini}}}  # Phase 1-3 (Phase 1-2 过渡期走 core/payloads/{sysroot,docker})
audiosys/
  jniLibs/arm64-v8a/{librosetta_audio.so, libpulsecommon-17.0.so, libpulse.so, libpulsecore-17.0.so, libprotocol-native.so}  # Phase 4
  kotlin/com/github/rosetta/audiosys/...                                     # Phase 4
  assets/{mnt/files/audio/..., licenses/audio/...}                           # Phase 4
displaysys/
  jniLibs/arm64-v8a/{librosetta_display.so, libgfxstream_backend.so}         # Phase 2
  kotlin/com/github/rosetta/displaysys/...                                   # Phase 2
  assets/{mnt/files/{display/..., graphics/...}, mnt/manifests/graphics.json, licenses/display/...}  # Phase 2
devtools/
  assets/host/devtools                                                       # Phase 1 ✅ 已落地
app/
  assets/{ui-image.tar, ui-image.json}                                       # Phase 1 ✅ 已落地
app-androidTest/
  assets/rootfs/busybox-aarch64                                              # Phase 0 ✅ 已落地
```

---

## 2. 已完成进度（Phase 0 & Phase 1）

### 2.1 Phase 0（已提交 `2540eb74`）✅
- **根 Bazel 8.4.2 骨架**：`MODULE.bazel`、`MODULE.bazel.lock`、`.bazelversion`、`.bazelrc`、`.bazelignore`、`BUILD.bazel`。
- **统一零重复工具链**：
  - `bazel/platforms/BUILD.bazel`：`libc` 约束（`bionic`/`gnu`/`musl`/`cosmo`）与 6 平台（`android_arm64_api26`、`linux_arm64_guest`、`linux_arm64_musl`、`x86_64_linux_gnu`、`cosmo_x64`、`cosmo_arm64`）。
  - `bazel/toolchains/ndk/{extensions.bzl,ndk_llvm_cc_toolchain_config.bzl}`：唯一 `@rosetta_ndk_tools`（读取 `gradle.properties` 的 `ndkVersion` 与 `cmakeVersion`；暴露 4 套 NDK-LLVM `cc_toolchain`、`clang`/`clang++`/`ld.lld`/`llvm-*`/`clang-format`/`libclang`、NDK Python 3.11.4 `py_runtime_pair`、`sdk_cmake`/`sdk_ctest`/`sdk_ninja`）。
    - **已解关键坑**：Android 工具链把 API 26 动态 `libc.so` 目录放 `-L` 最前，避免 NDK r30 静态 `libc.a` 的 `rust_eh_personality` 与 Rust libstd 冲突；4 套工具链统一用 `clang` 作 `gcc` driver 消除 `.c` 文件的 C++ 告警，Android 模式自动加 `-lc++_static -lc++abi -lm`；`linux_arm64_guest` 不默认链接 `-lc++`（防止 `xta64` 缺 `libc++.so.1`）。
  - `bazel/toolchains/rust/rust.MODULE.bazel`：Rust `1.100.0` 6 宿主 `repository_set`，显式区分 `aarch64-unknown-linux-gnu`（`//bazel/platforms:gnu`）与 `aarch64-unknown-linux-musl`（`//bazel/platforms:musl`）。
  - `bazel/toolchains/cosmocc/{extensions.bzl,cc_toolchain_config.bzl}`：Cosmocc `4.0.2` 双架构。
    - **已解关键坑**：`wrappers/{arch}-cc` 按源文件扩展名自动分发 `cosmo-cc`（`.c`/`.s`/`.S`）与 `cosmo-c++`（`.cpp` 及链接），且在链接命令使用 Bazel `@params` 文件时主动解析 `-o <out>` 并在链接后经 `/bin/sh bin/fixupobj` 修补 `.zip` 段，确保 `apelink` 正常融合。
  - `bazel/rules/{deb_sysroot.bzl,unpack_deb.py}`：拉取并 SHA-256 校验 5 个 Debian `.deb` 仓库（`@guest_glibc_sysroot`、`@guest_busybox`、`@winsys_guest_sysroot`、`@musl_arm64_sysroot`、`@x86_64_guest_sysroot`）。已修 `lib64 -> usr/lib64` usrmerge 与 `rctx.watch(unpack_deb.py)`。
  - `bazel/rules/{bundle_tree.bzl,stage_bundle.py}`：保留相对路径与可执行位地拼装 TreeArtifact。
  - `bazel/status/{workspace_status.sh,BUILD.bazel}`：`STABLE_MOBY_*`、`STABLE_ARCANE_*`、`DEVTOOLS_REVISION` 与 `config_setting(:stamped)`。
  - `bazel/lint/{no_duplicate_deps.py,BUILD.bazel}`：防重复外部依赖自动化门禁。
  - `bazel/toolchains/smoke/*`：6 平台 C/C++/Rust/Go/Py 冒烟目标 `//bazel/toolchains:smoke_all`。
- **契约层与工具就位**：`contracts/{proto,shim-abi,wayland}`、`tools/{uniffi-bindgen,xta64-bindings}`；`busybox-aarch64` 移出 Git LFS。

### 2.2 Phase 1（本次提交）✅
- **`guest/init/`**：`@tini` `v0.19.0` 源码（`bazel/overlays/tini.BUILD.bazel`，含 `-include libgen.h` 适配 musl）经 `//bazel/platforms:linux_arm64_musl` 编译出静态 ARM64 `docker-init`（92 KB）+ 迁入 `guest/init/licenses/tini`。
- **`guest/sysroot/`**：导出 `@guest_glibc_sysroot//:files`（`lib/*`、`licenses/*`、`SHA256SUMS`）。
- **`host/devtools/`**：
  - 源码已 `git mv` 自 `devtools/{ts,native,scripts,tests,package.json,pnpm-lock.yaml,pnpm-workspace.yaml,tsconfig.json}`，已彻底移除 `@bufbuild/buf`（受 `no_duplicate_deps` 守护）并删除 `CMakeLists.txt`/`vcpkg.json`/`gen-proto.mjs`/`buf.gen.yaml`。
  - `@gvisor_sandbox_options`（`bazel/rules/submodules.bzl`）+ `extract_gvisor_descriptor.py` -> `sandbox_options.binpb` -> `@rules_buf_toolchains//:buf` + `@devtools_npm` `protoc_gen_ts`（注：需 `env = {"BAZEL_BINDIR": ctx.bin_dir.path}`）生成 `build/generated/proto`。
  - `aspect_rules_js` 直接运行 `scripts/build.mjs`（`esbuild`）与 `tsc --noEmit`（`//host/devtools:typecheck_test`）；`devtools_revision` 默认 `"dev"`，仅 `--stamp`（release）读 `DEVTOOLS_REVISION`。
  - `@quickjs_ng` `v0.18.0`（`bazel/overlays/quickjs-ng.BUILD.bazel`）在 exec 平台编 `qjsc`、在 cosmo x64/arm64 编 `libqjs.a`；`@nghttp2//:nghttp2` 来自 BCR；`bazel/rules/{ape.bzl,link_ape.py}` 融合 Fat APE `devtools` & `devtools-tests`；`//host/devtools:devtools_host_test`（18 用例/177 断言）与 `//host/devtools:clang_format_test` 全绿。
- **`guest/arcane/`**：
  - `bazel/rules/submodules.bzl` 挂载只读 `@arcane_src`、固定 6 平台 SRI `@pnpm/exe.*@12.22.0` 的离线 `@arcane_pnpm_store`（`store.tar`，排除 macOS `dir-clone-cache`）、以及复用 `@go_sdk` Go `1.27.4` 的 `@arcane_go_modcache`（`gomodcache.tar`，`GOWORK=off` 避开上游 `go.work.sum` 陈旧哈希，尊重宿主 `GOPROXY` 回退 `proxy.golang.org` 并重试 3 次）。
  - `guest/arcane/build_frontend.py`（`--offline --frozen-lockfile --trust-lockfile`，显式带 `os.defpath` 让 `sh` 在沙箱 `PATH` 中可用）与 `build_backend.py`（`shutil.copy2` 而非 symlink 以满足 Go `//go:embed`，`GOWORK=off GOPROXY=off CGO_ENABLED=0 GOOS=linux GOARCH=arm64`）。
  - `bazel/rules/oci_image.{bzl,py}` 纯 Python 生成确定性单层 `ui-image.tar` + `ui-image.json`（注入固定 `@mozilla_cacerts` `cacert-2026-12-03.pem`），彻底删去 `rules_oci`。
- **双核交接面与清理**：
  - `//bazel/bundle:android` & `//bazel/bundle:android_test` 接入根 `build.gradle.kts` 的 `:syncNativeBundleDebug` / `:syncNativeBundleRelease` + consumable Configuration；`:core`、`:devtools`、`:app` 与 `tools/device/{main.go,upstream_rootfs.go}` 已切至 Bazel 交付。
  - **已修关键坑**：`BazelBundleTask.copyIfChanged` 显式对目标文件调用 `setWritable(true, false)`，防止 Bazel `0555` 只读输出在下游 Gradle `Sync`/`Copy`（如 `stageDebugAndroidTestAssets`、`stageRuntimeAssets`）二次覆写时报 `Permission denied`。
  - 已删除 `:sysroot`、3 个旧 Ivy 仓库、`libs.versions.toml` 的 `cosmocc`/`tini`、9 个旧 Gradle 任务类（`ApeLink`/`ClangFormat`/`GitRevision`/`NodeExec`/`OciImage`/`PnpmExec`/`PrepareCosmocc`/`SysrootPayload`/`VerifiedBinary`）、`CMakeBuild.cosmoccStamp` 及 `cmake/vcpkg` 下 cosmo/quickjs 文件。
  - `.bazelignore` 已加 `3rdparty` 与 `host/devtools/node_modules`。
  - **已通过验证**：`bazel test //...`（5/5 全绿：`no_duplicate_deps`、`smoke_py`、`clang_format_test`、`typecheck_test`、`devtools_host_test` 18 用例/177 断言）、`bazel build --config=android_{debug,release} //bazel/bundle:android //bazel/bundle:android_test`、`./gradlew ktlintCheck :toolchains:jar :deviceToolTest :app:assembleDebug :app:assembleDebugAndroidTest --warning-mode fail` 全绿，实查 `app-debug.apk` 与 `app-debug-androidTest.apk` 全部目标资产齐全。
- **接力后前 2 分钟可顺手做**：
  - 给 `guest/arcane:ui_image` 加固定平台+`opt` 的 `transition`（如 `linux_arm64_musl` + `compilation_mode = opt`），让 `bazel test //...`、`--config=android_debug`、`--config=android_release` 共享同一份缓存的 `ui-image.tar`，避免切换 config 时重复编 60s Arcane。
  - 新机器首次接力先跑一次 `bazel test //...` 与 `./gradlew qualityCheck --warning-mode fail` 确认新环境 NDK/SDK/Bazel 全部就绪，再直接开干 Phase 2。

---

## 3. 接力实施蓝图（Phase 2 ～ Phase 6）

### 公共基础设施注意（先读）
- **Rust `crate_universe`**：Phase 2 开始引入 Rust 第三方依赖。在 `MODULE.bazel` 声明主 workspace `crate = use_extension("@rules_rust//crate_universe:extensions.bzl", "crate")` 绑定 `Cargo.toml` + `Cargo.lock`（Phase 4 再为独立 `tests/bench/a64bench/Cargo.lock` 声明第二个 `crate.from_cargo`）。
- **4 个 `bindgen 0.73` crate**（`guest/graphics/wlroots`、`guest/graphics/window`、`guest/xta64`、`runtime/audio`）：统一用 `cargo_build_script` 注入 `LIBCLANG_PATH`（指向 `@rosetta_ndk_tools//:libclang` 所在目录）与 `CLANG_PATH`（`@rosetta_ndk_tools//:clang`），绝不引入 `rules_rust_bindgen`。
- **统一 `uniffi_kotlin_bindings` 规则（`bazel/rules/uniffi.bzl`）**：在 Phase 2 首次创建，Phase 2（`runtime/display`）、Phase 3（`runtime/shim`）、Phase 4（`runtime/audio`）共用。调用 `//tools/uniffi-bindgen`（`cfg = "exec"`，纯 Rust `rust_binary`）消费**未 strip 符号表**的 `.so` 与 `uniffi.toml`，产出 `declare_directory("kotlin")`（含 `com/github/rosetta/.../*.kt`）。
- **统一 `elf_audit` 规则（`bazel/rules/elf_audit.{bzl,py}`）**：在 Phase 2 首次创建，复用 `@rosetta_ndk_tools//:llvm_readelf` 与 `:llvm_nm` 实现：
  1. Android API 26 动态符号导入审计（替代 `winsys/native/android/link.cmake.in` 与 `displaysys/audit-symbols.cmake.in`）；
  2. Linux Guest AArch64 ELF64 / 禁 `DT_RUNPATH` / 校验 `DT_RPATH` / `GLIBC <= 2.38` / 禁止 `NEEDED` / 精确导出符号集审计（替代 `winsys/native/pack-bundle.cmake.in`）；
  3. `xta64` `boot` 零 `libc++.so.1` 依赖检查。

---

### Phase 2：图形栈（`3rdparty/gfxstream`、`runtime/display`、`guest/graphics`）与 `guest/xta64`（原生 Bazel Box64 & MobileGlues）

#### 2.1 `3rdparty/gfxstream` 并入根图（零子模块改动）
- **实查结论（已读完 `3rdparty/gfxstream/{MODULE.bazel,BUILD.bazel,third_party/third_party.MODULE.bazel,third_party/mesa/mesa.MODULE.bazel}`）**：
  - 不要用 `local_path_override`（不支持 `patches`）。
  - **最佳解法**：在 `bazel/rules/submodules.bzl` 增加 `_gfxstream_repo`（导出 `@gfxstream`）：
    - 软链镜像 `3rdparty/gfxstream` 全部子目录与文件（只读，绝不改动子模块）；
    - 仅覆写根目录 `BUILD.bazel`（把 `package_group(name = "gfxstream", packages = ["//..."])` 改为 `packages = ["public"]`）和 `third_party/mesa/BUILD.mesa.bazel`（把内部 targets 开放 `//visibility:public`，供 `winsys-window` 读取 Mesa 头文件与源码路径）。
    - 在 Bzlmod 中，由根模块扩展实例化的 `@gfxstream` 自动继承根模块 repo mapping！
  - 新增 `bazel/overlays/gfxstream.MODULE.bazel` 并在 `MODULE.bazel` 中 `include("//bazel/overlays:gfxstream.MODULE.bazel")`，仅声明 `gfxstream` 真正需要的 6 个外部仓（**不拉取** `amber`/`angle`/`deqp`/`swiftshader`/`vvl`/`toolchains_llvm`/`rules_android_ndk`/`abseil-cpp`/`vulkan_headers`）：
    - `git_repository`：`@libdrm`（`f241f822...`）、`@mesa`（`6e4a7708...`，带 `@gfxstream//third_party/mesa:PATCH.0001_...`）、`@mako`（`51505647...`）、`@markupsafe`（`63efa552...`）、`@pyyaml`（`41309b0b...`），`build_file` 均直接引用 `@gfxstream//third_party/...:BUILD.*.bazel`。
    - `crate` extension 声明 `@mesa_crate_deps`（直接照搬 `3rdparty/gfxstream/third_party/mesa/mesa.MODULE.bazel` 的 9 个 crate spec：`cfg-if 1.0.0`、`thiserror 2.0.11`、`libc 0.2.116`、`log 0.4`、`remain 0.2`、`thiserror 1.0.23`、`zerocopy 0.8.13 (derive)`、`rustix 1.0.7`、`mach2 0.7.0`）。
  - 注意：`3rdparty/gfxstream/third_party/vulkan:gfxstream_vulkan_headers` 已自带 Vulkan `1.4.363` 头文件，直接作为 MobileGlues 的 `deps`！

#### 2.2 `runtime/display`
- **`git mv`**：
  - `displaysys/{Cargo.toml,build.rs,uniffi.toml}` 与 `displaysys/src/*.rs` -> `runtime/display/`（保留 `displaysys/src/main/kotlin`、`displaysys/src/test`、`displaysys/src/androidTest`、`displaysys/consumer-rules.pro` 在 `displaysys/` 等待 Phase 5 迁入 `android/displaysys/`）。
  - `winsys/native/android/{android_window_bridge.cpp,android_window_bridge.h}` -> `runtime/display/bridge/`。
  - 将 21 行 `winsys/src/bionic26.rs` 重写为 15 行 `runtime/display/bridge/bionic26.c`（`aligned_alloc` 委托 `posix_memalign`，消除把整份 Rust `libstd` 拖入 `libgfxstream_backend.so` 的问题）。
- **关键构建细节**（已核对 `winsys/native/android/{renderer.cmake,link.cmake.in}` 与 `displaysys/{CMakeLists.txt,build.rs,audit-symbols.cmake.in}`）：
  - `bionic26`（`cc_library`，`alwayslink = True`）+ `android_window_bridge`（`cc_library`，`alwayslink = True`，`copts = ["-std=c++17", "-fvisibility=hidden", "-Wall", "-Wextra", "-Werror"]`，包含 `@gfxstream//host/common/include` 与 `@gfxstream//third_party/drm/include`）。
  - `libgfxstream_backend.so`：`cc_binary(linkshared = True)`，依赖 `@gfxstream//host:gfxstream_backend_shared`（或 `gfxstream_backend` 静态依赖树）、`:android_window_bridge`、`:bionic26`，加 `linkopts`：
    - `-Wl,--wrap=createSubWindow`
    - `-Wl,--wrap=destroySubWindow`
    - `-Wl,--wrap=moveSubWindow`
    - `-Wl,--wrap=_ZN9gfxstream4host2gl23shouldEnableCoreProfileEv`
    - `-Wl,-u,aligned_alloc`
  - 用 Starlark transition 为 `libgfxstream_backend.so` 局部注入 `--per_file_copt=(heap_memory|vk_common_operations)\.cpp$@-D__ANDROID_UNAVAILABLE_SYMBOLS_ARE_WEAK__`（API 26 弱符号声明）。
  - `librosetta_display.so`：`rust_shared_library`（feature `android-display`），`prost` 改用 `@protobuf//:protoc`（移除 `displaysys/Cargo.toml` 的 `protoc-bin-vendored`！），链接 `:libgfxstream_backend.so` 与 `-landroid -lEGL -lGLESv2`；另有宿主机 `rust_test` 替代原 `:displaysys:hostTest`！
  - 产出 `uniffi_kotlin_bindings`（`kotlin/com/github/rosetta/displaysys/...`）、2 份 API 26 符号审计门禁（验证 `libgfxstream_backend.so` 必须导出 12 个 bridge/wrap 符号 + 全部导入在 NDK API 26 桩库；验证 `librosetta_display.so` 全部非弱导入在 API 26 桩库 + `libgfxstream_backend.so`）与 `licenses/display/{Rosetta-GPL-3.0.txt,gfxstream-LICENSE.txt}`。

#### 2.3 `guest/graphics`（原生 Bazel MobileGlues，彻底零 CMake）
- **`git mv`**：
  - `winsys/{platform,gfxstream,wlroots,config.json}` -> `guest/graphics/{platform,window,wlroots,config.json}`。
  - `displaysys/src/main/assets/mnt/*` -> `guest/graphics/assets/mnt/`（保留原有可执行位脚本！检查 `find displaysys/src/main/assets -type f -ls` 确认哪些文件带 `+x`）。
- **原生 Bazel MobileGlues（`bazel/overlays/mobileglues.BUILD.bazel` + `@mobileglues_src` repo rule）**：
  - 已完整读取 `3rdparty/mobileglues/MobileGlues-cpp/CMakeLists.txt`、`3rdparty/glslang/BUILD.gn`、`3rdparty/SPIRV-Cross/CMakeLists.txt`：
    1. `glslang`：用 NDK Python 3.11.4 跑 `build_info.py` 生成 `include/glslang/build_info.h`，编 `BUILD.gn` 的核心 ~46 个 `.cpp` + `glslang/OSDependent/Unix/ossource.cpp` + `glslang/ResourceLimits/ResourceLimits.cpp`（`ENABLE_SPIRV=1`、`GLSLANG_OSINCLUDE_UNIX`、不开 `ENABLE_HLSL`/`ENABLE_OPT`）；
    2. `spirv_cross`：仅 6 个 `.cpp`（`spirv_cross.cpp`、`spirv_parser.cpp`、`spirv_cross_parsed_ir.cpp`、`spirv_cfg.cpp`、`spirv_glsl.cpp`、`spirv_cross_c.cpp`，`-DSPIRV_CROSS_C_API_GLSL=1`）；
    3. `libmobileglues.so`：`CMakeLists.txt` 第 90–129 行共 38 个 C/C++ 文件（`config/cJSON.c` 用 `-std=gnu99`，其余 C++20 `-w -fvisibility=hidden -funwind-tables -D_THREAD_SAFE -fPIC`），`deps = [":glslang", ":spirv_cross", "@gfxstream//third_party/vulkan:gfxstream_vulkan_headers"]`，`includes = ["includes", "include", "3rdparty/xxhash"]`，`linkopts = ["-lc++", "-lc++abi", "-lunwind", "-ldl", "-Wl,-Bsymbolic-functions", "-Wl,--disable-new-dtags", "-Wl,-rpath,$ORIGIN/winsys:$ORIGIN", "-Wl,--gc-sections"]`（opt 模式加 `-flto=thin`）。
- **7 个 gfxstream 客体库**：用 transition 切到 `//bazel/platforms:linux_arm64_guest` + `--linkopt=-Wl,--disable-new-dtags` + `--linkopt=-Wl,-rpath,$ORIGIN:$ORIGIN/..` + `-lc++` 链接，直接构建 `@gfxstream//guest/...` 的 7 个目标（`libEGL_emulation.so`、`libGLESv1_CM_emulation.so`、`libGLESv2_emulation.so`、`libGLESv1_enc.so`、`libGLESv2_enc.so`、`libOpenglCodecCommon.so`、`libOpenglSystemCommon.so`）。
- **3 个客体 Rust cdylib**：
  - `guest/graphics/window`（`libwinsys-window.so`：`cargo_build_script` 跑 `bindgen 0.73` + `cxx-build`，注入 `@gfxstream` 与 `@mesa` 路径及 `@winsys_guest_sysroot` 路径，链接 `libOpenglSystemCommon.so` 与 `-lc++`）；
  - `guest/graphics/platform`（`libwinsys-platform.so`：`gl_generator`）；
  - `guest/graphics/wlroots`（`libwlroots-rosetta.so`：`prost` 改用 `@protobuf//:protoc` 移除 `protoc-bin-vendored`，`bindgen 0.73` 读 `@winsys_guest_sysroot` 头文件，带 `exports.map` 版本脚本，审计精确 7 导出符号 & 禁 `libEGL`/`libGLESv2`/`libprotobuf-c`/`libc++`）。
- **打包、12 个转发 DSO、Linker Script、`SHA256SUMS` 与 `mnt/manifests/graphics.json`**：
  - 完整复刻 `winsys/native/pack-bundle.cmake.in`：strip 全部 `.so`、拷入 `libc++.so.1`/`libc++abi.so.1`/`libunwind.so.1`（来自 `@winsys_guest_sysroot//:cxx_runtime_libs`）、用 NDK Clang 生成 12 个 ~2 KB 无软链转发 DSO、写 `lib/libEGL.so` linker script `INPUT ( libEGL.so.1 )\n`、收集全部 8 份许可证、写 `SHA256SUMS`、跑完整 `elf_audit` 校验、生成 `mnt/manifests/graphics.json`（与 `ModuleRuntimeAssets.kt` 格式一致：合并静态 `assets/mnt/files/{display,graphics}` 与生成的 `graphics` 树中的全部可执行文件路径嵌套 JSON 对象）。

#### 2.4 `guest/xta64`（放开 `xta64/AGENTS.md:5`，原生 Bazel Box64 5 步 DAG，彻底零 CMake）
- **`git mv`**：
  - `xta64/{Cargo.toml,src,interop,etc,tests,LICENSE*}` -> `guest/xta64/`（删除 `xta64/cmake/`、`xta64/build.rs`、`xta64/build_script/`、`xta64/build.gradle.kts`）。
  - `xta64/tools/xta64-build/src/elf.rs` -> 独立 CLI `tools/xta64-elf-patch/`（新增简单 `main.rs` 接收 `<input_elf> <output_elf> <interp>`，原地修补 `PT_INTERP` 与 `DT_RUNPATH -> DT_RPATH` 并验证零 `libc++.so.1` 依赖，删除旧 `xta64/tools/xta64-build` 其余代码）。
- **原生 Bazel Box64（`bazel/overlays/box64.BUILD.bazel` + `@box64_src` 只读 repo rule）**：
  - 已完整读取 `3rdparty/box64/CMakeLists.txt`、`xta64/cmake/xta64.cmake` 与 `xta64/build_script/{bindings.rs,box64.rs}`：
  - **5 步 DAG**：
    1. **Step 1 (`cbindgen`)**：调用 `//tools/xta64-bindings`（或独立小工具）从 `guest/xta64/src/exports.rs` 生成 `xta64_ffi.h` 与 `xta64_abi_check.c`；
    2. **Step 2 (Box64 代码生成)**：用 NDK Python 3.11.4 跑 `@box64_src//:rebuild_wrappers.py` 生成 `src/wrapped/generated/{wrapper.c,wrapper.h,functions_list.txt}` 与 `tools/gen_dynacache_hashes.py` 生成 `src/dynacache_hashes.h`，并写 `src/git_head.h`（空定义，带 `-DNOGIT`）；
    3. **Step 3 (Box64 `mainobj` 原生 `cc_library`)**：
       - 编译宏：`-std=gnu11 -funwind-tables -fvisibility=hidden -DARM64 -DNOGIT -DCONFIG_64BIT`（**不开** `DYNAREC`/`ARM_DYNAREC`/`BOX32`/`ANDROID`）；
       - 将 `src/libtools/signals.c`、`src/tools/bridge.c`、`src/os/sysinfo.c` 拆成 3 个独立 `cc_library` 分别挂 `-include guest/xta64/interop/{signals,bridge,sysinfo}.h`；
       - 其余 `OS_LINUX_SRC`（除 `sysinfo.c`）+ `ELFLOADER_SRC`（含生成的 `wrapper.c`、`x86syscall.c`、`obstack.c`、`libdl.c`、`vulkanoverlay.c`、除 `signals.c`/`bridge.c`）+ `WRAPPEDS`（`CMakeLists.txt` 第 594–870 行）编成 `box64_mainobj`；
       - 同套宏与头编译 `xta64_abi_check.c` 做 C/Rust ABI 签名签核；
       - 用 NDK `clang -DARM64 -E -P` 预处理 `wrapper.c` 生成 `simple_wrappers.rs`（逻辑在原 `xta64/build_script/bindings.rs:321-391`，可直接写成 40 行 Python 脚本！）。
    4. **Step 4 (`bindgen 0.73` + `rust_static_library`)**：
       - `cargo_build_script` 用 NDK `libclang` + `@winsys_guest_sysroot` 头文件生成 `box64_bindings.rs`、`signals_bindings.rs`、`bridge_bindings.rs`（去掉原 `zig_include_paths`，直接传 `@winsys_guest_sysroot` 路径 + `-D__GLIBC_MINOR__=37`！）；
       - `rust_static_library(name = "xta64_rust", crate_features = ["loader"], ...)` 带 `-C panic=abort -C relocation-model=static`（通过 transition 或 `rustc_flags`）。
    5. **Step 5 (C 链接 + `//tools/xta64-elf-patch`)**：
       - `cc_binary`（带 `xta64_interp_slot` 与 `box64_mainobj` + `xta64_rust`，`-no-pie -Wl,--export-dynamic -rdynamic -Wl,--image-base=0x34800000 -Wl,--disable-new-dtags -Wl,-rpath,/mnt/asl/sysroot/lib -Wl,--no-as-needed -lc -lm -ldl -lrt -lpthread -lresolv -lutil -Wl,--as-needed -lgcc_s`）；
       - 经 `//tools/xta64-elf-patch` 写入 `PT_INTERP=/mnt/asl/sysroot/lib/ld-linux-aarch64.so.1`、`DT_RPATH` 并硬断言零 `libc++.so.1`！
       - 打包 `guest/xta64:payload`（`boot`、`etc/`、许可证）进 `//bazel/bundle:android` 的 `core/payloads/xta64`。

#### 2.5 Phase 2 清理与验收
- **删除**：`:winsys`、`:xta64`、`winsys/vcpkg.json`、`settings.gradle.kts` 的 `debianWinsysSnapshot` Ivy 仓库、`displaysys/src/main/assets/mnt/`、`displaysys/CMakeLists.txt`、`displaysys/audit-symbols.cmake.in`、`DebianSysroot.kt`、`ModuleRuntimeAssets.kt`、`Xta64Payload.kt`、`PayloadTask.kt`。
- **更新**：`displaysys/build.gradle.kts` 改为纯 Android 壳，消费 `bazelNativeBundle{Debug,Release}` 的 `displaysys/{jniLibs,kotlin,assets}`；`core/build.gradle.kts` 移除 `xta64Payload`（全部 `core/payloads/{sysroot,docker,xta64}` 均来自 Bazel）。
- **验收**：`bazel test //...`、`bazel build --config=android_debug //bazel/bundle:android`、`./gradlew qualityCheck :app:assembleDebug --warning-mode fail` 全绿；检查 APK 包含 `libgfxstream_backend.so`、`librosetta_display.so`、`assets/mnt/files/graphics/*`（48 项）、`assets/mnt/manifests/graphics.json`、`assets/mnt/files/xta64/boot`。

---

### Phase 3：Go 核心（`runtime/sentry`）与执行引擎（`runtime/shim`）联合迁移 + 合并 `:shim` 进 `:core`

- **为什么合在一起**：`shim` 的 `hosted-abi` 需要读取 `core` systrap Go 类型；同阶段把 `runtime/sentry` 纳入 `rules_go` 后，立即把 `tools/hosted-abi` 改为消费 `GoArchive` `.x` 导出文件，零阶段倒置。
- **Go 依赖域（`MODULE.bazel`）**：
  - `go_deps` 主域（`runtime/sentry/go.mod`）：通过 `go_deps.from_file(go_mod = "//runtime/sentry:go.mod")` + 7 条本地只读 submodule 映射（`3rdparty/{platforms,buildkit,moby,moby/api,moby/client,sys/mount,gvisor}`，或用 `gazelle` `local_path`/repo rule 挂载只读 fork，绝不修改 `3rdparty/*`）。
  - `stateify_go_deps` 隔离域（`use_extension("@gazelle//:extensions.bzl", "go_deps", isolated = True)`）：绑定 `tools/stateify/go.mod`，拉取含 `tools/go_stateify` 的上游 gVisor，避免与 `core` 的 `go` 分支冲突。
- **`runtime/sentry`**：
  - `git mv` `core/{go.mod,go.sum,bind,pkg,cmd,assets/*.go}` -> `runtime/sentry/`（保持 `module github.com/Android-Subsystem-for-Linux/rosetta/core` 不变，免改百处 Go import；更新 `go.mod` 7 条 `replace => ../../3rdparty/...`）。
  - 用 `@rules_buf_toolchains//:buf` + `protoc-gen-go` + `protoc-gen-go-grpc` 在输出树生成 Go proto（彻底删除 `core/api/` 落盘与 `tools/protogen/`）。
  - 用 `//tools/xta64-bindings` 在输出树生成 `abi_generated.go`（彻底删除 `pkg/sentry/extensions/shim/abi_generated.go` 落盘）。
  - 用 Starlark `stateify` 规则调用上游 `go_stateify` 在输出树生成 5 个包的 `*_state_autogen.go`（`boot`、`binfmt`、`ntsync`、`shim`、`decorfs`；`systrap` 副本保留自带的 `*_autogen.go` 与 `sighandler.built-in.arm64.bin` `embedsrcs`）。
  - 新增 `tools/gobind-bazel/`（~150 行 Go，消费 `rules_go` `GoArchive` `.x` 导出文件，调 `golang.org/x/mobile/bind` 库生成 `.go`/`.c`/`.h`/`.java` + 2 行 `proguard.txt`，不跑 `go list`），再由 `go_binary(linkmode = "c-shared")` 带 5 个 build tags（`rosetta_mobile_assets` + 4 个 `exclude_graphdriver_*`）、`CGO_LDFLAGS="-llog -lm -ldl"`、`-Wl,-z,max-page-size=16384`、`STABLE_MOBY_*` ldflags 编译出 `libgojni.so`！
  - Bazel 独占合并 `core/assets/mnt/mainfest.json` + `mnt/files/{sysroot,docker,xta64}`（并经 `select()` `embedsrcs` 喂给 `!rosetta_mobile_assets`）。
  - 新增 Go 宿主单测 + `golangci-lint`（BCR 或预编译 tool，删除 `tools/golangci`）进 `bazel test`。
- **`tools/hosted-abi` & `runtime/shim`**：
  - `git mv shim/tools/hosted-abi tools/hosted-abi`：新增 `-export pkg=path.x` 参数（15 行改动，见已读的 `shim/tools/hosted-abi/main.go:350-360`），彻底去掉 `go list`！
  - `git mv shim/{Cargo.toml,build.rs,uniffi.toml,src,tests,examples}` -> `runtime/shim/`；移除 `protoc-bin-vendored`（全仓 `Cargo.toml`/`Cargo.lock` 至此彻底清零 `protoc-bin-vendored`，立即加入 `bazel/lint/no_duplicate_deps.py` 禁令！），`build.rs` 读 `env::var_os("PROTOC")` 与 `env::var_os("HOSTED_ABI_RS")` 并完整保留 XXH3-128 `SHIM_COMPILER_FINGERPRINT` 计算！
  - `rust_shared_library` 编 `libshim.so` + `uniffi_kotlin_bindings` + 宿主 `rust_test` + Clippy test。
- **合并 `:shim` 进 `:core`**：
  - 删除 `shim/` 目录与 `settings.gradle.kts` 的 `include(":shim")`；
  - 将原 `shim/consumer-rules.pro` 合并进 `core/consumer-rules.pro`，在 `core/build.gradle.kts` 补齐 `implementation(libs.androidx.annotation)`，把 `core/build.gradle.kts` 精简为纯 Android 壳消费 `bazelNativeBundle{Debug,Release}` 的 `core/{jniLibs,java,kotlin,proguard,assets}`！
  - 删除 `GomobileBind.kt`、`ExtractJavaSources.kt`、`RuntimeAssets.kt`、`core/assets/files/` 与 `.gitignore` 中的 Go 生成物条目。

---

### Phase 4：`runtime/audio` + `tools/device` / `tests/*` + 彻底清除 `vcpkg`、`Corrosion`、`Zig` 与旧 `toolchains/`

- **`bazel/rules/meson_build.bzl`（~70 行直调规则，零 `rules_foreign_cc`）**：
  - 驱动 **BCR `@meson`（跑在 NDK Python 3.11.4 上）+ BCR `@pkgconf` + `@rosetta_ndk_tools//:sdk_ninja`**；
  - 自动从当前 `android_arm64_api26` `cc_toolchain` 渲染 Android ARM64 `--cross-file`（`clang`/`clang++`/`llvm-ar`/`llvm-strip` + `--target=aarch64-linux-android26`），传入 `PKG_CONFIG` 与 `PKG_CONFIG_LIBDIR`。
- **`runtime/audio`**：
  - `http_archive` 拉固定 `libsndfile`（零外部依赖纯 C `cc_library` + 固定 Android arm64 `config.h` + `.pc` 模板）、`speexdsp`（纯 C `cc_library` + `speexdsp_config_types.h` + `.pc`）、`pulseaudio 17.0`（复用 `cmake/vcpkg/ports/pulseaudio/{android-embedded.patch,ltdl.h,android-bionic-compat.{c,h}}` 移入 `runtime/audio/pulseaudio/`，走 `meson_build` 产出 4 个动态 `.so`、路径脱敏后的 `config.h` + `src/pulsecore/*.h` + `ltdl.h` 与 3 份 PulseAudio 许可证 + libsndfile/speexdsp copyright）。
  - `git mv audiosys/{Cargo.toml,build.rs,uniffi.toml}` + `audiosys/src/*.rs` + `audiosys/src/main/assets/mnt/` -> `runtime/audio/`；`oboe-rs` + `bindgen 0.73` + `uniffi_kotlin_bindings` + 6 份许可证并入 `//bazel/bundle:android` 的 `audiosys/`。
  - 精简 `audiosys/build.gradle.kts` 为纯 Android 壳。
- **`tools/device`、`tools/systrap-sync`、`tests/*`**：
  - `git mv shim/tools/{hosted-tests,queue-tests,syscall-tests} tests/shim-device/`；`queue-tests`/`syscall-tests` 改由 Bazel `go_library` 显式组合 `systrap` + overlay 源码成独立测试目标，彻底消除 `go build -overlay`。
  - 为 `tools/device` 涉及的 7 组基准/探针/客体程序（`tests/bench/{a64bench[独立 Cargo.lock],cpubench,box64bench,jitbench,a64dispatch}`、`tests/upstream/*.S`、`guest/xta64/tests/guest/*.s`、`execution_device.c`、`xta64_floating_test`）、`runtime/shim` examples、`runtime/sentry/cmd/control-probe`、`tests/devtools`、`tests/ntsync` 补齐 Bazel targets（全用 NDK LLVM + Debian sysroots，**彻底无 Zig**）。
  - `tools/device` 改用 `BUILD_WORKSPACE_DIRECTORY` 与 runfiles / `bazel build` 消费上述产物、`//host/devtools:devtools`、`@guest_busybox` 及 `@rosetta_ndk_tools` 暴露的 `sdk_cmake`/`sdk_ctest`/`llvm_objcopy`/`llvm_objdump`。
- **大清理**：
  - **彻底删除 `3rdparty/corrosion` 子模块**（`git submodule deinit -f 3rdparty/corrosion && git rm -f 3rdparty/corrosion` + 清理 `.gitmodules`）；
  - 删除 `cmake/vcpkg/`、`.cargo/config.toml`、`audiosys/{CMakeLists.txt,vcpkg.json}`、旧 `toolchains/` 中全部外部工具链胶水（`PrepareVcpkg.kt`、`CMakeBuild.kt`、`CMakeScript.kt`、`GoExec.kt`、`GoLint.kt`、`CargoExec.kt`、`ToolExec.kt`、`ToolArchive.kt`、`Toolchain.kt`、`ToolchainPlugin.kt`）；
  - 改造 `BazelBundleTask.kt` 脱离旧 `Toolchain.kt`：直接从 `local.properties`（`bazel.bin` / `sdk.dir`）+ 登录 shell PATH 定位 `bazelisk`/`bazel`，从 `gradle.properties` 的 `ndkVersion` 组装 `ANDROID_HOME` & `ANDROID_NDK_HOME` 传入 Bazel。
  - 新增 `//bazel/lint:format` runnable target（统一驱动 rustfmt / gofmt / clang-format）。

---

### Phase 5：Android 工作区收口进 `android/` 与 Gradle 极薄化

- **整体 `git mv` 进 `android/`**：
  - 10 个模块：`app`、`arch`、`core`、`audiosys`、`displaysys`、`devtools`、`proto`、`uds`、`ksp`、`annotations`；
  - 构建外壳：`gradle/`、`gradlew`、`gradlew.bat`、`gradle.properties`、`settings.gradle.kts`、`build.gradle.kts`；
  - `toolchains/` -> `android/build-logic/`（仅保留 `AndroidApplicationPlugin.kt`、`AndroidLibraryPlugin.kt`、`Conventions.kt`、`JvmPlugin.kt`、`BazelBuildLock.kt`、`BazelBundleTask.kt`、`GeneratedDirectory.kt`、`GenerateSplashPortraits.kt`，约 350 行；从 `libs.versions.toml` 与 `android/build-logic/build.gradle.kts` 删除 `commons-compress`、`xz`、`vcpkg`！）。
- **同步修正路径**：
  - `bazel/toolchains/ndk/extensions.bzl`：改为读取 `android/gradle.properties`（优先 `android/gradle.properties`，因为 `gradle.properties` 已迁入 `android/`）！
  - `android/build.gradle.kts`：`BazelBundleTask.workspacePath` 指向 `rootDir.parentFile.absolutePath`；`ktlintCheck` 读 `../.editorconfig` 并覆盖 `android/build-logic/`；`qualityCheck` 补齐 `:displaysys:testDebugUnitTest`！
  - `android/proto/build.gradle.kts`：`srcDir("../../contracts/proto")`。
  - `android/app/build.gradle.kts`：splash 原图路径改为 `../docs/design/mascot-splash-still.png`。
  - `.gitattributes`：`/app/src/main/res/drawable-v31/mascot_splash_vector.xml` 改为 `/android/app/src/main/res/drawable-v31/mascot_splash_vector.xml`。
  - `.golangci.yml`：5 处排除路径更新为 `runtime/sentry/pkg/sentry/platform/systrap/...`。
  - `.bazelignore`：精简为 `android`、`3rdparty`、`host/devtools/node_modules`、`tests/build`、`target`、`.tools` 等（清理已删除的旧根目录 `app/build` 等条目）。
  - 删除根目录遗留空目录 `mgl/`。
- **验收**：连续两次构建（`bazel test //...` + `android/gradlew -p android qualityCheck :app:assembleDebug :app:assembleDebugAndroidTest --warning-mode fail`），二次构建零重做，工作树与全部子模块 100% 干净。

---

### Phase 6：CI、文档与 `AGENTS.md` 同步、终检与直接 Push

- **重写 `.github/workflows/ci.yml`**：
  - 接入 Bazel 缓存，移除多余的 `actions/setup-go` 与宿主 Cargo 清理步骤；
  - 读取 `android/gradle.properties` 的 `ndkVersion`/`cmakeVersion`；
  - 双质量门：`bazel test //...` + `android/gradlew -p android qualityCheck :app:assembleDebug :app:assembleDebugAndroidTest --warning-mode fail`；
  - 校验 `android/app/build/outputs/apk/debug/app-debug.apk` 包含全部关键 `.so` 与 `assets/`。
- **同步文档与 `AGENTS.md`**（遵守 `AGENTS.md` §6 中文现行设计规范，不写开发日记）：
  - `docs/development/{building,third-party,quality,protobuf}.md`、`runtime/audio/.../NOTICE.txt`（移除 vcpkg 文案）；
  - 根 `AGENTS.md`（§1 构建、外部依赖单一来源铁律、Go 生成物零落盘、契约路径、§2/§4 双质量门、§5 `bazel run //tools/device`）；
  - 模块 `AGENTS.md`（尤其 `xta64/AGENTS.md` -> 迁至 `guest/xta64/AGENTS.md` 并放开 Box64 CMakeLists 约束；`3rdparty/AGENTS.md` 移除 corrosion；`audiosys`/`core`/`devtools`/`displaysys`/`shim` 同步更新目录路径与符号链接 `CLAUDE.md`）。
- **删除本交接文档**：`git rm docs/todo/Bazel_Dual_Core_Migration_Handoff_2026-12-03.md`。
- **终检 & Push**：
  1. `bazel mod graph` 复查零重复依赖；
  2. `bazel test //...` 全绿；
  3. `android/gradlew -p android qualityCheck :app:assembleDebug :app:assembleDebugAndroidTest --warning-mode fail` 全绿；
  4. 二次构建零重做，`git status` 与 `git submodule status` 100% 干净；
  5. `git push origin main`，并在回复中给出供用户触发真机 baseline 的新命令（`bazel run //tools/device -- upstream ...` / `box64` 等）。
