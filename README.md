# Rosetta

Rosetta runs arm64 Linux workloads inside Android service worker processes using gVisor's sentry. The `core` backend starts from the upstream arm64 systrap source and uses Frida Gum Stalker to intercept guest `svc` instructions.

This repository is in migration. The acceptance gate is the arm64 gVisor baseline: at least 184 passes among the established 253 cases, with no unexpected failures. A successful build or syscall probe is not a baseline result.

See [architecture](docs/architecture.md) and [migration gates](docs/migration.md).
