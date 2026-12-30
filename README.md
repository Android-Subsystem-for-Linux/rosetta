# [![Rosetta — Android Subsystem for Linux](docs/assets/rosetta.webp)](docs/README.md)

<p align="center">
  <a href="https://github.com/Android-Subsystem-for-Linux/rosetta/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Android-Subsystem-for-Linux/rosetta/ci.yml?branch=main&style=flat-square&logo=githubactions&logoColor=white&label=CI" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0%20%2B%20%C2%A77-2563EB?style=flat-square" alt="AGPL-3.0 with Section 7 Exception"></a>
  <img src="https://img.shields.io/badge/Android-minSdk%2029%20%C2%B7%20targetSdk%2037-3DDC84?style=flat-square&logo=android&logoColor=black" alt="Android minSdk 29 targetSdk 37">
  <img src="https://img.shields.io/badge/Zero%20Root-No%20ADB%20%C2%B7%20No%20Phantom%20Kills-0F172A?style=flat-square" alt="Zero Root, No ADB, Immune to Phantom Process Killer">
  <a href="docs/README.md"><img src="https://img.shields.io/badge/docs-63%20guides%20(zh--CN)-C93474?style=flat-square" alt="63 Engineering Docs (Simplified Chinese)"></a>
</p>

<p align="center">
  <strong>English</strong> &nbsp;·&nbsp; <a href="README.zh-CN.md">简体中文</a>
</p>

> **Documentation language note:** In-depth engineering documentation under [`docs/`](docs/README.md) is authored in **Simplified Chinese**. Read [Architecture at a Glance](#architecture-at-a-glance) and [Comparison](#comparison-with-other-linux-on-android-approaches) below for a complete English technical overview.

**Run unmodified `arm64`, `x86`, and `x86_64` Linux containers, full hardware-accelerated Wayland desktops, and native ARM64 Wine apps inside a modern Android app (`minSdk 29`, `targetSdk 37`) — zero root, zero KVM, zero ADB, and immune to Android's Phantom Process Killer.**

[Architecture](#architecture-at-a-glance) · [Quick start](#quick-start) · [Comparison](#comparison-with-other-linux-on-android-approaches) · [Features](#features) · [Benchmarks](#capabilities--benchmarks) · [Limitations](#limitations) · [Mascot](docs/assets/mascot.md) · [Full docs](docs/README.md)

[![Rosetta architecture: SupervisorService orchestrating core execution (engine, sentry, executor) over platform/asl shared memory and on-demand hardware virtualization splits](docs/assets/architecture.svg)](docs/assets/architecture.svg)

## Architecture at a Glance

- **Why Android Services + in-memory binary translation**: Android 10+ blocks `execve()` from writable app directories (W^X), and Android 12+ kills unmanaged `fork()` child processes once they exceed 32 (Phantom Process Killer). To stay within stock Android rules with zero host `execve()`, Rosetta runs containers and workers inside a 512-slot Android `Service` pool (`:employee0..511`). Guest instructions run through `shim`, a single-layer dynamic binary translator written in Rust (64 MiB sparse L1 Arena + persistent `SHC3` L2 cache) that translates `arm64`, Linux `x86`/`x86_64` (via Box64/Box32), and native ARM64 Wine 10/11 (ARM64EC/WoW64 PE DLLs) directly to A64 in memory.
- **User-space Linux kernel (`Sentry`) & storage (`decorfs`)**: Each container runs an isolated gVisor `Sentry` kernel with an in-process `decorfs` storage layer (`AFS2`/`AFM2` v3 256-bucket metadata + `Exclusive` VFS cache), built-in `/dev/ntsync`, direct `usbdevfs` passthrough with no user-space relay, and uncompressed 16 KiB EROFS guest images mapped straight from APK/Split `lib/arm64-v8a/libasl.erofs.*.so`. On Android devices with 16 KiB kernel pages, three-layer [sub-page virtualization](docs/subsystems/execution/subpage-virtualization.md) keeps standard 4 KiB Linux and Wine binaries working transparently.
- **10 SPI roles across 14 App Bundle modules**: A single `:supervisor` foreground service orchestrates the core processes — `engine` (`dockerd` + embedded `containerd` + BuildKit + flat L2 bridge), `sentry`, and `executor` — plus 7 on-demand hardware splits (`graphics` + 3 native-only Vulkan driver splits `graphics_{turnip,panvk,radv}`, `audio`, `codec`, `camera`, `bluetooth`, `tpm`, `inference` + `inference_{qnn,neuropilot}`) and `split_devtools`. A separate `:webui` process serves the built-in management UI on a random loopback port protected by a 256-bit `rosetta_gate` cookie.
- **Single-source cross-language contracts (`contracts/`)**: Every cross-language boundary shares one canonical schema in `contracts/`: Kotlin↔Kotlin uses `@BinderService` coroutine RPC and brokerless `BinderDiscovery`; Kotlin↔Go uses dual-action `gobind` (JNA + KotlinPoet); Kotlin↔Rust uses `UniFFI 0.33`; Sentry↔Executor uses `IExecutor` NDK Binder plus the `platform/asl` shared-memory doorbell; and non-realtime extensions use peer-to-peer D-Bus without a daemon (`zbus` ↔ `godbus` with `SCM_RIGHTS` FD passing).
- **Comparison & security boundaries**: See the [5-way comparison below](#comparison-with-other-linux-on-android-approaches) ([Chinese extended notes](docs/architecture/comparison.md)) and [Limitations](#limitations). All Employee processes share the app's unprivileged UID — **only run trusted images** ([security model](docs/architecture/security.md)).

## Quick start

Requires an **arm64 Android 10+ (API 29)** device (4 KiB and 16 KiB kernels supported out of the box).

```sh
git clone --recursive https://github.com/Android-Subsystem-for-Linux/rosetta.git && cd rosetta
bazel run --config=local //tests/device -- install --serial "$DEVICE_SERIAL"
```

Open **Rosetta** on your phone to pull images, run containers, toggle hardware extensions, and launch a full-screen virtual display — **no ADB or Developer Options required on-device**.

*Optional*: extract the cross-platform **Cosmopolitan Fat APE** CLI (`x86_64` + `aarch64`, macOS / Linux / Windows) from the installed APK to control the phone from your computer with stock `docker --context asl`:

```sh
adb -s "$DEVICE_SERIAL" shell -T content read \
  --uri content://com.github.asl.rosetta.devtools/host/devtools > devtools
chmod +x devtools && ./devtools --device "$DEVICE_SERIAL" docker
```

```sh
docker --context asl run --rm --platform linux/amd64 alpine uname -m
docker --context asl build -t rosetta-phosh:trixie tests/desktop/phosh
docker --context asl run -d --name rosetta-desktop rosetta-phosh:trixie
./devtools --device "$DEVICE_SERIAL" display open rosetta-desktop
```

See the [running guide](docs/guide/running.md), [canonical `dev.asl.*` labels](docs/guide/labels.md), [`devtools runsc` & OCI](docs/guide/cli-and-oci.md), and [troubleshooting](docs/guide/troubleshooting.md).

## Comparison with other Linux-on-Android approaches

| | **Rosetta (ASL)** | **[Oronix](https://github.com/qrzbing/oronix)** | **[Droidspaces](https://github.com/ravindu644/Droidspaces-OSS)** | **[Termux](https://github.com/termux/termux-app) / [`proot`](https://github.com/proot-me/proot) / [Winlator](https://github.com/brunodev85/winlator) / [DroidDesk](https://github.com/orailnoor/DroidDesk)** | **[Android Linux Terminal (AVF)](https://source.android.com/docs/core/virtualization)** |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Prerequisites & SDK** | **Zero root, zero KVM, zero ADB/Developer Options** on-device; modern `minSdk 29` · `targetSdk 37` (4 KiB / 16 KiB kernels) | Zero root, zero VM (Android 10+, `arm64-v8a`); recommends lifting Android 12+ Phantom Process Limit via ADB/Settings | **Root required** (KernelSU / Magisk / APatch) + **custom kernel** with namespaces/cgroups enabled | Zero root; Android 12+ requires Developer Options / ADB to lift the 32-process cap; typically pins `targetSdk ≤ 28` for Android 10+ W^X (`execve` ban) | Zero root; requires **pKVM-capable devices** (Pixel / select Android 15+ hardware) |
| **Execution & process model** | User-space Linux kernel (gVisor `Sentry`) + in-memory dynamic binary translator written in Rust (`shim`) inside AMS-managed `Service` workers (`:employee0..511`, zero host `execve`, **immune to Phantom Process Killer**) | In-process `janux` (`seccomp-bpf` + `SIGSYS` + userspace `exec`); hot syscalls run natively on host kernel (6–30× faster than `proot`) | Native host kernel containers (PID/Mount/Net/IPC/UTS/User namespaces + cgroups v1/v2); runs outside app lifecycle | Native Bionic (`Termux`) or `ptrace`-based `proot` syscall interception; unmanaged `fork()`/`execve()` child processes | Full Linux guest kernel inside a hardware-backed **pKVM** virtual machine |
| **Containers, init & ecosystem** | Embedded **`dockerd` + `containerd` + BuildKit** + `runsc` OCI, namespaces, cgroups, `/dev/ntsync`, live checkpoint/restore, native host WebUI | Shared `/nix` multi-instance ecosystem + Nix Store & presets; no kernel containers, `systemd`, Docker, or `/dev/fuse` | Full distros (Ubuntu/Debian/Arch/Alpine/NixOS/OpenWrt) with **real `systemd`/OpenRC (PID 1)** & nested Docker/Podman | `pkg`/`apt`, `proot` distro rootfs, or Wine containers; no real Docker Engine or kernel namespaces | Full Debian VM with real kernel, `systemd`, Docker, and FUSE |
| **x86 / x64 & Windows** | Built-in **single-layer `shim` (A64/x86/x64)** via `/dev/xta64` for Linux Box64/Box32 & native ARM64 Wine 10/11 (ARM64EC/WoW64); multi-arch `containerd` | ARM64 native; optional Box64 + Wine + DXVK preset via Nix | Multi-arch binary matching host CPU (no built-in ISA translation); x86 on ARM relies on guest Box64/QEMU | ARM64 native; Winlator bundles Box64/FEX + Wine for Windows apps & games | ARM64 guest kernel; x86 relies on guest `binfmt`/Box64/QEMU |
| **Display & GPU** | **Exclusive virtual DRM/KMS (`/dev/dri/card0`)** + Tier 1 HWC direct scanout for unmodified Phosh/Plasma/GNOME; stock GLES 3.2 & Vulkan 1.1–1.4 + MobileGlues GL 4.0 / Zink GL 4.6 + built-in Turnip/PanVK/RADV | **Built-in Wayland & rootless X11** (per-app Android windows, split-screen, DnD, stylus, external 4K, VR cast); Turnip (Adreno) & exp. Mali PanVK + Zink (CPU fallback elsewhere) | Headless core; desktop via external [Zygone](https://github.com/ravindu644/zygone) (root module), Anland, or `Termux:X11` with native `/dev` GPU / VirGL / Turnip | External [`Termux:X11`](https://github.com/termux/termux-x11) / VNC / built-in X11 server; VirGL / Turnip / Vortek depending on tool | Early graphical display / `virgl` virtualization |
| **Networking & hardware I/O** | Flat L2 bridge, NAT, port publishing, per-network bind + USB (`usbdevfs`), Bluetooth (BlueZ), vTPM 2.0, V4L2/VA-API codec, CameraX, Oboe audio & KServe v2 NPU (**public Android SDK APIs only**) | Shared host network; PulseAudio↔AAudio (with mic), rumble gamepads, stylus pressure, KeyBridge & native file portals | Real kernel NetNS (NAT / OpenWrt Gateway / Macvlan) + one-toggle direct host `/dev` passthrough (USB, block devices, GPU) | Shared host network; `Termux:API` / PulseAudio / USB via companion tools; limited kernel peripheral virtualization | Virtualized VM networking & storage; limited host peripheral passthrough |
| **Strengths & trade-offs** | **99.3% native GPU**, **96.2% native SciMark2**, **1.34× Box64 CoreMark**; higher syscall/`fork` cost (Sentry IPC & AMS Service pool) | Near-native CPU/I/O hot path in a **~1.4 MB APK**; browsers/Electron disable sandbox (`--no-sandbox`) due to shared `seccomp`, GPU accel depends on Turnip/PanVK | **100% native speed** (~450 KB binary, 150–750 ms boot, survives app kill); default privileged containers (optional `userns`), high setup barrier | Zero overhead for native Bionic (`Termux`), heavy `ptrace` I/O overhead under `proot`; mature CLI & Windows gaming ecosystems | Strongest hardware VM isolation & real kernel; VM RAM/boot overhead and narrow device availability |

## Features

<table>
<tr>
<td width="50%" valign="top">
<a href="docs/assets/showcase/docker-remote.webp"><img src="docs/assets/showcase/docker-remote.webp" alt="Host Docker CLI and Compose driving Rosetta containers alongside the on-device WebUI dashboard"></a>
<h3>Docker Engine &amp; host CLI</h3>
Runs embedded <code>dockerd</code>, <code>containerd</code>, BuildKit, and a flat L2 bridge on-device with a native host WebUI (<code>:webui</code>). Connect from macOS, Linux, or Windows using stock <code>docker --context asl</code> via a single cross-platform Fat APE binary.
<p><a href="docs/subsystems/engine/overview.md">Container engine</a> · <a href="docs/architecture/app-ui.md">App &amp; WebUI</a> · <a href="docs/subsystems/devtools/overview.md">DevTools CLI</a></p>
</td>
<td width="50%" valign="top">
<a href="docs/assets/showcase/multi-isa.webp"><img src="docs/assets/showcase/multi-isa.webp" alt="Single-layer dynamic binary translator (shim, written in Rust) achieving 96.2% native SciMark2, 92.2% native CoreMark on ARM64, and 1.34x stock Box64 on x86_64"></a>
<h3>Single-layer multi-ISA binary translation</h3>
A custom JIT compiler written in Rust (<code>shim</code>) translates <code>arm64</code> ELF, Linux <code>x86</code>/<code>x86_64</code> (Box64/Box32), and native ARM64 Wine 10/11 (ARM64EC &amp; WoW64) straight to A64 in one layer — no double translation — backed by a persistent <code>SHC3</code> L2 code cache.
<p><a href="docs/subsystems/execution/overview.md">shim DBT</a> · <a href="docs/subsystems/execution/x64-compat.md">x86 / x64 compat</a> · <a href="docs/subsystems/execution/wine-compat.md">Wine ARM64EC / WoW64</a></p>
</td>
</tr>
<tr>
<td valign="top">
<a href="docs/assets/showcase/desktop-gpu.webp"><img src="docs/assets/showcase/desktop-gpu.webp" alt="Unmodified Wayland desktops on virtual DRM/KMS with Tier 1 HWC direct scanout and 99% native GPU benchmarks"></a>
<h3>Native desktops &amp; 99% native GPU</h3>
Exclusive virtual DRM/KMS (<code>/dev/dri/card0</code>), <code>evdev</code> input, and Tier 1 HWC direct scanout run unmodified Phosh, Plasma Mobile, and GNOME 48.7 desktops. Supports Vulkan 1.1–1.4, GLES 3.2, MobileGlues GL 4.0, Mesa Zink GL 4.6, external <code>Presentation</code> displays with an OLED touchpad/stylus companion, and built-in or custom Vulkan driver injection (Turnip, PanVK, RADV).
<p><a href="docs/subsystems/graphics/architecture.md">Graphics architecture</a> · <a href="docs/subsystems/graphics/input-and-external.md">Input &amp; external display</a> · <a href="docs/subsystems/graphics/desktop-integration.md">Desktop integration</a> · <a href="docs/subsystems/graphics/rendering.md">Rendering stack</a></p>
</td>
<td valign="top">
<a href="docs/assets/showcase/hardware-io.webp"><img src="docs/assets/showcase/hardware-io.webp" alt="Zero-root hardware virtualization built on public Android SDK APIs for USB, Bluetooth, vTPM 2.0, hardware video codec, camera, and audio"></a>
<h3>Zero-root hardware virtualization</h3>
Every peripheral uses public Android APIs only — zero root, zero Shizuku, zero <code>@hide</code>. Provides direct <code>usbdevfs</code> passthrough (no user-space relay), BlueZ LGPL <code>AF_BLUETOOTH</code>, TEE-backed vTPM 2.0, 171 FPS V4L2/VA-API video, CameraX <code>/dev/video*</code>, and AAudio MMAP Exclusive audio.
<p><a href="docs/subsystems/devices/usb.md">USB</a> · <a href="docs/subsystems/devices/bluetooth.md">Bluetooth</a> · <a href="docs/subsystems/devices/tpm.md">vTPM 2.0</a> · <a href="docs/subsystems/media/codec.md">Codec</a> · <a href="docs/subsystems/media/camera.md">Camera</a> · <a href="docs/subsystems/media/audio.md">Audio</a></p>
</td>
</tr>
<tr>
<td valign="top">
<a href="docs/assets/showcase/npu-inference.webp"><img src="docs/assets/showcase/npu-inference.webp" alt="KServe v2 and NVIDIA Triton gRPC host NPU inference with ONNX Runtime, Qualcomm QNN, MediaTek NeuroPilot, and zero-copy /dev/shm"></a>
<h3>Host NPU &amp; KServe v2 inference</h3>
Exposes a standard NVIDIA Triton / KServe v2 gRPC endpoint at <code>/mnt/asl/run/inference/grpc.sock</code>, backed by ONNX Runtime, NNAPI, Qualcomm QNN (Hexagon HTP), and MediaTek NeuroPilot, with SIGBUS-safe zero-copy tensor sharing over <code>/dev/shm</code>.
<p><a href="docs/subsystems/inference/overview.md">Accelerated inference</a> · <a href="LICENSE-EXCEPTION">AGPL §7 NPU exception</a></p>
</td>
<td valign="top">
<a href="docs/assets/showcase/conformance-net.webp"><img src="docs/assets/showcase/conformance-net.webp" alt="255/259 gVisor ARM64 syscall targets, 34/34 official Box64 suite, 13.59 Gbps host TCP, and 581 ns decorfs stat"></a>
<h3>Verified ABI, networking &amp; <code>decorfs</code></h3>
Passes 255/259 upstream gVisor ARM64 syscall targets (14,231 tests) and 34/34 official Box64 tests. Delivers 13.59 Gbps host TCP, 7.12 Gbps NAT, 3.95 Gbps zero-retransmit L2 bridge, and 581 ns cached POSIX <code>stat</code> on an unprivileged app directory.
<p><a href="docs/results/acceptance.md">Acceptance results</a> · <a href="docs/subsystems/kernel/network.md">Networking</a> · <a href="docs/subsystems/decorfs/overview.md">decorfs</a></p>
</td>
</tr>
</table>

### More workflows

- **Native ARM64 Wine 10/11** — Ships lightweight, CRT-free PE emulator DLLs (`asl.xtajit64.dll` for ARM64EC and `asl.xtajit.dll` for WoW64) in `/mnt/asl/opt/xta64/wine/` alongside `/dev/ntsync`, translating Windows x86/x64 directly on `shim`. See [Wine compatibility](docs/subsystems/execution/wine-compat.md).
- **Live Checkpoint & Restore** — Snapshot running containers (including `--leave-running` and TEE-encrypted vTPM 2.0 state) and resume in a fresh Sentry process. See [checkpoint & restore](docs/subsystems/kernel/checkpoint.md).
- **Direct OCI runtime (`devtools runsc`)** — Boot bare rootfs directories without Docker Engine. See [`devtools runsc` & OCI](docs/guide/cli-and-oci.md).
- **Zero-copy system integration** — Opt-in per-network routing (`dev.asl.network.bind`), read-only host/system fonts (`dev.asl.fonts`), and hot-reloaded Android CA certificates (`dev.asl.ca-certs`).

## Capabilities & Benchmarks

All host virtualization extensions are **opt-in via standard OCI labels** (`dev.asl.*`, disabled by default; see [canonical `dev.asl.*` reference](docs/guide/labels.md)):

| Domain | Labels (`dev.asl.*`) | Exposed Inside Container |
| :--- | :--- | :--- |
| **Display & GPU** | `graphics`, `graphics.vulkan-driver` | Exclusive DRM/KMS (`/dev/dri/card0`), `/dev/input/event0..6`, Vulkan 1.1–1.4 (incl. Turnip / PanVK / RADV), GLES 3.2, GL 4.0/4.6, external `Presentation` + OLED touchpad/stylus |
| **Audio, Codec & Camera** | `audio`, `codec`, `camera` | PulseAudio (`asl_output`/`asl_input`), V4L2/VA-API `/dev/video32..33`, CameraX `/dev/video0..N` (CPU/AHB zero-copy) |
| **Hardware Peripherals** | `bluetooth`, `usb`, `tpm`, `tpm.name` | BlueZ LGPL `AF_BLUETOOTH` (`hci0`), direct `/dev/bus/usb/*` passthrough (no relay), TEE-encrypted vTPM 2.0 (`/dev/tpm{0,rm0}`) |
| **NPU & Host Integration** | `inference`, `fonts`, `ca-certs`, `network.bind`, `allow-suid` | KServe v2 / Triton gRPC + zero-copy `/dev/shm` (ORT, NNAPI, QNN HTP, NeuroPilot), host/system fonts, hot-reloaded Android CA bundle, per-network routing & `sudo` |

Headline results were measured on a **Redmi 22101317C (Snapdragon 4 Gen 1 / Adreno 619, Android 14)** in `release` mode: compute benchmarks use the standalone Hosted driver on dual Cortex-A78 cores; GPU, desktop, and network use `rosetta-release.apk`; audio was measured on an Honor YAL-AL10 (`release`), and hardware video decode on Qualcomm Venus (`debug`):

### CPU & binary translation (`shim`)

| Benchmark | A64 Native | `shim` A64 | Stock Box64 | `shim` x64 | `shim` A64 / Native | `shim` x64 / Box64 |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| **CoreMark** (iterations/s ↑) | 17,677 | **16,296** | 9,056 | **12,164** | **92.2%** | **1.34×** |
| **SciMark2** (MFlops ↑) | 1,765 | **1,698** | 1,075 | **1,092** | **96.2%** | **1.02×** |
| **7-Zip `b`** (MIPS ↑) | 3,003 | **2,610** | 2,263 | **2,214** | **86.9%** | **0.98×** |
| **SQLite `speedtest1`** (seconds ↓) | 5.28 s | **8.38 s** | 10.86 s | **11.12 s** | **63.0%** | **0.98×** |

Full syscall, library-call, and PMU attribution live in [shim.md](docs/results/shim.md).

### GPU, desktops, media, networking, storage & conformance

| Workload | Baseline / Native | Rosetta | Ratio / Result | Report |
| :--- | ---: | ---: | :--- | :--- |
| **GFXBench 5.0 Aztec Ruins** (ES 3.2 & Vulkan, 1080p/1440p) | 18.49 / 6.81 / 19.56 / 7.11 | **18.49 / 6.77 / 19.32 / 7.04 FPS** | **99.3% geomean** | [gpu.md](docs/results/gpu.md) |
| **`vkmark` 800×600 / 1080×1920** (Vulkan, 13 scenes) | 4,776 / 1,587 | **4,729 / 1,491** | **99.0% / 94.0%** | [gpu.md](docs/results/gpu.md) |
| **Phosh / Plasma Mobile / GNOME 48.7** (120 Hz) | Tier 1 HWC `DEVICE` | **106.2 FPS** drag · **0 ms** idle | **+0 KiB** EGL leak (4-app 240 s soak) | [desktop.md](docs/results/desktop.md) |
| **HW Video Codec & Audio** (1080p60 · MMAP) | FFmpeg SW / pure socket | **171 FPS dec · 52 FPS enc · 25.9 ms** | **13–30×** enc / **2.23×** audio CPU drop | [codec.md](docs/results/codec.md) · [audio.md](docs/results/audio.md) |
| **TCP Networking & `decorfs`** | 23.84 Gbps `lo` / 6.6 µs `Shared` | **13.59 / 7.12 / 3.95 Gbps · 581 ns** | **0 retransmits** bridge · **11.4×** `stat` | [network.md](docs/results/network.md) · [filesystem.md](docs/results/filesystem.md) |
| **ABI Conformance** (gVisor ARM64 · Box64) | Upstream suites | **255/259** (14,231 tests) · **34/34** | + 16 KiB kernel & Wine 11.16 E2E | [acceptance.md](docs/results/acceptance.md) |

## Limitations

- **Same-UID security model** — All Employee processes share the app's unprivileged UID, and only `a64-exec-*` threads install a lightweight seccomp denylist. Only run trusted images ([security model](docs/architecture/security.md)).
- **Kernel & virtual address limits** — The guest virtual address window is capped at **312 GiB**; `64 KiB` host kernels, `io_uring`, and `nftables` are unsupported, and host-rejected terminal ioctls return errors directly instead of silently downgrading TTY behavior.
- **Checkpoint scope** — Live checkpoint works on standard containers and containers with vTPM enabled only. Containers that enable other hardware extensions (such as graphics, audio, camera, Bluetooth, or USB), use `--network host`, or run in multi-container pods do not support checkpoint.
- **Full boundary list** — See [known limitations](docs/architecture/overview.md#已知限制).

## Building from source & License

A single **Bazel 9 (Bzlmod + BuildBuddy RBE)** build covers all 7 languages. You can also open the repository root directly in **Android Studio** via the thin Gradle IDE bridge (`settings.gradle.kts` + `tools/gradle-bridge/`):

```sh
# Build monolithic APKs, modular Split APKs, and 14-module Android App Bundles (.aab)
bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_release_splits //app:rosetta_release_aab

# Run the unified quality gate (all 7 languages, linters, Qodana K2, ELF/APK/DAG audits)
bazel test --build_tests_only //...

# Format the entire repository
bazel run --config=local //bazel/lint:format
```

See [building guide](docs/development/building.md), [quality gates](docs/development/quality.md), [AGENTS.md](AGENTS.md), and the **63-document, 6-layer engineering reference** in [docs/README.md](docs/README.md) *(authored in Simplified Chinese)*.

Released under **[GNU Affero General Public License v3.0 (AGPL-3.0)](LICENSE)** with an **[AGPL-3.0 §7 Additional Permission](LICENSE-EXCEPTION)** for linking unmodified proprietary hardware acceleration runtimes (Qualcomm QNN / Hexagon HTP, MediaTek NeuroPilot, vendor GPU/Vulkan/NPU user-space drivers). Built on [gVisor](https://gvisor.dev/), [Moby / Docker](https://github.com/moby/moby), [containerd](https://containerd.io/), [BuildKit](https://github.com/moby/buildkit), [Arcane](https://github.com/getarcaneapp/arcane) (BSD-3-Clause upstream of `app/webui`), [Box64](https://github.com/ptitSeb/box64), [gfxstream](https://android.googlesource.com/platform/hardware/google/gfxstream), [MobileGlues](https://github.com/MobileGL-Dev/MobileGlues), [Mesa](https://www.mesa3d.org/), [PulseAudio](https://www.freedesktop.org/wiki/Software/PulseAudio/), [Oboe](https://github.com/google/oboe), [BlueZ](https://www.bluez.org/), [libtpms](https://github.com/stefanberger/libtpms), [ONNX Runtime](https://onnxruntime.ai/), and [Cosmopolitan](https://github.com/jart/cosmopolitan).
