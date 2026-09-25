# Migration gates

## Source and build

- Root Git history starts here. Third-party forks are local `rosetta` branches at their selected release nodes.
- The gVisor fork records mmap minimum address, binfmt, and xattr changes as separate commits.
- Only the upstream systrap arm64 build closure enters `core`. Generated gVisor Go sources and the arm64 `sysmsg` blob are produced by upstream Bazel rules.
- Gradle, Go, Rust, and C builds use ordinary toolchain commands. Android output contains one `libgojni.so`.

## Functional gates

1. Stalker intercepts an arm64 `svc` in an Android worker without executing the host syscall, preserving the original PC and registers.
2. Worker and sentry exchange a syscall request and result using gVisor's systrap shared memory protocol.
3. Worker memory mappings and file descriptors match sentry expectations; mapping FDs cross processes with `SCM_RIGHTS`.
4. Guest thread lifecycle, signals, clone/fork, exec, and page faults work without host ptrace or clone-created stub processes.
5. The arm64 baseline passes at least 184 of 253 cases, with no unexpected failures.

The current direct Stalker probe checks only gate 1 in an emulator shell process. Gate 1 additionally needs an app service process check.
