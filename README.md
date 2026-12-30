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

> **Documentation language note:** In-depth engineering documentation under [`docs/`](docs/README.md) is authored in **Simplified Chinese**. Read [Architecture at a Glance](#architecture-at-a-glance) below for a complete English technical map.

**Run unmodified `arm64`, `x86`, and `x86_64` Linux containers, full hardware-accelerated Wayland desktops, and native ARM64 Wine payloads inside a modern Android app (`minSdk 29`, `targetSdk 37`) — zero root, zero KVM, zero ADB, and immune to Android's Phantom Process Killer.**

[Architecture](#architecture-at-a-glance) · [Quick start](#quick-start) · [Benchmarks](#capabilities--benchmarks) · [Comparison](docs/architecture/comparison.md) · [Capabilities](docs/guide/labels.md) · [Mascot](docs/assets/mascot.md) · [Full docs](docs/README.md)

[![Rosetta architecture: SupervisorService orchestrating core execution (engine, sentry, executor) over platform/asl shared memory and on-demand hardware virtualization splits](docs/assets/architecture.svg)](docs/assets/architecture.svg)

## Architecture at a Glance

- **Why AMS Services + in-memory DBT**: Android 10+ blocks `execve()` from writable app directories (W^X) and Android 12+ kills unmanaged `fork()` children past 32. Rosetta runs every container and worker inside a 512-slot Android `Service` pool (`:employee0..511`), while our single-layer Rust dynamic binary translator (`shim`, 64 MiB sparse L1 Arena + `SHC3` L2 cache) translates `arm64`, Linux `x86`/`x86_64` (via Box64/Box32), and native ARM64 Wine 10/11 (ARM64EC/WoW64 PE DLLs) directly to A64 with zero host `execve()`.
- **User-space Linux kernel (`Sentry`) & storage (`decorfs`)**: Each container runs an isolated gVisor `Sentry` with in-process `decorfs` (`AFS2`/`AFM2` v3 256-bucket metadata + `Exclusive` VFS cache), built-in `/dev/ntsync`, zero-relay `usbdevfs` passthrough, and 16 KiB uncompressed EROFS guest images mapped straight from APK/Split `lib/arm64-v8a/libasl.erofs.*.so`. On 16 KiB Android kernels, 3-layer [sub-page virtualization](docs/subsystems/execution/subpage-virtualization.md) keeps standard 4 KiB Linux and Wine binaries working transparently.
- **10 SPI roles across 14 App Bundle modules**: A single `:supervisor` FGS orchestrates `engine` (`dockerd` + embedded `containerd` + BuildKit + flat L2 bridge), `sentry`, `executor`, plus 7 on-demand optional splits (`graphics` + 3 pure-native Vulkan driver splits `graphics_{turnip,panvk,radv}`, `audio`, `codec`, `camera`, `bluetooth`, `tpm`, `inference` + `inference_{qnn,neuropilot}`) and `split_devtools`. An independent `:webui` process serves the native management UI over a random loopback port protected by a 256-bit `rosetta_gate` cookie.
- **Single-source cross-language contracts (`contracts/`)**: Kotlin↔Kotlin uses `@BinderService` coroutine RPC + brokerless `BinderDiscovery`; Kotlin↔Go uses dual-action `gobind` (JNA + KotlinPoet); Kotlin↔Rust uses `UniFFI 0.33`; Sentry↔Executor uses `IExecutor` NDK Binder + `platform/asl` shared-memory doorbell; non-realtime extensions use brokerless P2P D-Bus (`zbus` ↔ `godbus` with `SCM_RIGHTS`).
- **Full comparison & limitations**: See [comparison with Oronix / Droidspaces / Termux / AVF](docs/architecture/comparison.md) and [known limitations](docs/architecture/overview.md#已知限制). All Employee processes share the app's unprivileged UID (lightweight seccomp on `a64-exec-*` threads only) — **only run trusted images** ([security model](docs/architecture/security.md)).

## Quick start

Requires an **arm64 Android 10+ (API 29)** device (4 KiB and 16 KiB kernels supported out of the box).

```sh
git clone --recursive https://github.com/Android-Subsystem-for-Linux/rosetta.git && cd rosetta
bazel run --config=local //tests/device -- install --serial "$DEVICE_SERIAL"
```

Open **Rosetta** on your phone to pull images, run containers, toggle hardware extensions, and launch a full-screen virtual display — **no ADB or Developer Options required on-device**.

*Optional*: extract the cross-platform **Cosmopolitan Fat APE** CLI (`x86_64` + `aarch64`, macOS / Linux / Windows) from the installed APK to use stock `docker --context asl`:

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

## Capabilities & Benchmarks

All host virtualization extensions are **opt-in via standard OCI labels** (`dev.asl.*`, disabled by default):

| Domain | Labels (`dev.asl.*`) | Exposed Inside Container |
| :--- | :--- | :--- |
| **Display & GPU** | `graphics`, `graphics.vulkan-driver` | Exclusive DRM/KMS (`/dev/dri/card0`), `/dev/input/event0..6`, Vulkan 1.1–1.4 (incl. Turnip / PanVK / RADV), GLES 3.2, GL 4.0/4.6, external `Presentation` + OLED touchpad/stylus |
| **Audio, Codec & Camera** | `audio`, `codec`, `camera` | PulseAudio (`asl_output`/`asl_input`), V4L2/VA-API `/dev/video32..33`, CameraX `/dev/video0..N` (CPU/AHB zero-copy) |
| **Hardware Peripherals** | `bluetooth`, `usb`, `tpm`, `tpm.name` | BlueZ LGPL `AF_BLUETOOTH` (`hci0`), zero-relay `/dev/bus/usb/*`, TEE-encrypted vTPM 2.0 (`/dev/tpm{0,rm0}`) |
| **NPU & Host Integration** | `inference`, `fonts`, `ca-certs`, `network.bind`, `allow-suid` | KServe v2 / Triton gRPC + zero-copy `/dev/shm` (ORT, NNAPI, QNN HTP, NeuroPilot), host/system fonts, hot-reloaded Android CA bundle, per-network routing & `sudo` |

Headline results on **Redmi 22101317C (Snapdragon 4 Gen 1 / Adreno 619, Android 14)** in `release` mode (audio on Honor YAL-AL10 `release`; video decode on Qualcomm Venus `debug`):

| Workload | Baseline / Native | Rosetta | Ratio / Result | Report |
| :--- | ---: | ---: | :--- | :--- |
| **CoreMark / SciMark2** (`shim` A64 vs Native) | 17,677 / 1,765 | **16,296 / 1,698** | **92.2% / 96.2%** (`x64` **1.34×** Box64) | [shim.md](docs/results/shim.md) |
| **GFXBench 5.0 Aztec Ruins** (ES 3.2 & Vulkan) | 18.49 / 6.81 / 19.56 / 7.11 | **18.49 / 6.77 / 19.32 / 7.04 FPS** | **99.3% geomean** (`vkmark` **99.0%**) | [gpu.md](docs/results/gpu.md) |
| **Phosh / Plasma Mobile / GNOME 48.7** (120 Hz) | Tier 1 HWC `DEVICE` | **106.2 FPS** drag · **0 ms** idle | **+0 KiB** EGL leak (4-app 240 s soak) | [desktop.md](docs/results/desktop.md) |
| **HW Video Codec & Audio** (1080p60 · MMAP) | FFmpeg SW / pure socket | **171 FPS dec · 52 FPS enc · 25.9 ms** | **13–30×** enc / **2.23×** audio CPU drop | [codec.md](docs/results/codec.md) · [audio.md](docs/results/audio.md) |
| **TCP Networking & `decorfs`** | 23.84 Gbps `lo` / 6.6 µs `Shared` | **13.59 / 7.12 / 3.95 Gbps · 581 ns** | **0 retransmits** bridge · **11.4×** `stat` | [network.md](docs/results/network.md) · [filesystem.md](docs/results/filesystem.md) |
| **ABI Conformance** (gVisor ARM64 · Box64) | Upstream suites | **255/259** (14,231 tests) · **34/34** | + 16 KiB kernel & Wine 11.16 E2E | [acceptance.md](docs/results/acceptance.md) |

## Building from source & License

Single **Bazel 9 (Bzlmod + BuildBuddy RBE)** build across all 7 languages; open the repo root in **Android Studio** directly via the thin Gradle IDE bridge (`tools/gradle-bridge/`):

```sh
bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_release_aab
bazel test --build_tests_only //...
```

See [building guide](docs/development/building.md), [quality gates](docs/development/quality.md), [AGENTS.md](AGENTS.md), and the full docs index in [docs/README.md](docs/README.md).

Released under **[AGPL-3.0](LICENSE)** with an **[AGPL-3.0 §7 Additional Permission](LICENSE-EXCEPTION)** for linking unmodified proprietary hardware acceleration runtimes (Qualcomm QNN, MediaTek NeuroPilot, vendor GPU/NPU drivers). Built on gVisor, Moby/containerd/BuildKit, Arcane (`app/webui` BSD-3-Clause), Box64, gfxstream, MobileGlues, Mesa, PulseAudio, Oboe, BlueZ, libtpms, ONNX Runtime, and Cosmopolitan.
