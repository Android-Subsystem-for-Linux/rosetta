# Architecture

## Process layout

The Android app binds to a gateway service. Each guest execution worker is a separate Android service process. `workers` owns service lifetime, slot assignment, and Android APIs. `core` owns the gVisor sentry and process control. Kratos carries process control messages. An Android worker receives shared memory and mapping file descriptors through a Unix domain socket with `SCM_RIGHTS`.

The system ships one Go shared library, `libgojni.so`. Go calls native code only through the stable `a64shim` ABI. `a64shim` owns Frida Gum, native guest execution, and any direct host C calls. Rust calls C through `cbinding` and exposes the safe wrapper from `binding`.

## Backend boundary

`core/pkg/sentry/platform/systrap` contains the upstream arm64 build closure as the starting point. It is being adapted to `core/pkg/sentry/platform/rosetta`. The target keeps gVisor's syscall message, queue, shared context, and register protocols. Android service workers replace systrap's clone-created stub processes. Stalker replaces seccomp/SIGSYS as the guest syscall interception mechanism.

These substitutions affect two paths:

1. Guest `svc` traps carry arm64 registers to the sentry and return the emulated result.
2. Sentry requests host memory operations in the worker, including `mmap`, `munmap`, and `mprotect`.

Stalker provides instruction interception. It does not provide systrap's address-space setup, stub syscall executor, page-fault delivery, thread scheduling, or security isolation. The worker and shim must implement the required behavior explicitly. Compatibility and baseline results have priority over matching systrap's isolation properties.

## Extension ownership

The gVisor fork carries only integration interfaces and narrowly scoped platform changes. The `binfmt` and `xattr` implementations live in `core` outside `third_party/gvisor`. Third-party repositories remain pinned to upstream release points and are not pushed from this migration.

The x64 directories are placeholders; this migration builds arm64 only.
