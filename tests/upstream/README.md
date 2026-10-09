# arm64 系统调用基线

本目录使用 gVisor `release-20260921.0`（提交 `26f3455a4cb9a377354c33aeac049080a077c79c`）的原版 syscall 测试。Bazel 仅构建测试件；Android 产品仍由 Gradle、Rust 和 Go 构建。当前先验收 4 KiB 页设备。

在仓库根目录执行：

```sh
./gradlew :app:assembleDebug
adb -s <设备序列号> uninstall com.github.rosetta.app
adb -s <设备序列号> install app/build/outputs/apk/debug/app-debug.apk
(cd core && GOOS=android GOARCH=arm64 CGO_ENABLED=0 go build -o ../tests/build/runsc ./cmd/runsc)
tests/upstream/fetch_build.sh
JOBS=2 TEST_TIMEOUT=600 tests/upstream/runner.sh
```

`RUNSC_DEVICE` 可指定设备。定点复验可设置 `TARGETS='uname_test fork_test'`，也可设置 `GTEST_FILTER` 只运行某个目标内的用例。runner 使用 debug 应用的 `run-as` 把 glibc、测试件和上游辅助程序放在应用私有根文件系统中。每个测试有独立 OCI bundle，原始 stdout/stderr 和目标结果写在忽略的 `tests/build/upstream/arm64/` 下。

独占指令、x18、向量访存、字面量和缓存维护探针单独构建，不计入上游 255 个目标：

```sh
tests/upstream/build_guest_probes.sh
TEST_BIN_DIR="$PWD/tests/build/probes/arm64/bin" \
  TARGETS='exclusive_linear_test exclusive_branch_test x18_guest_test x18_memory_guest_test ld2_post_guest_test cache_maintenance_guest_test literal_guest_test' \
  tests/upstream/runner.sh
```

runner 使用 `-platform rosetta` 启动本后端，同时保留 `TEST_ON_GVISOR=systrap` 作为上游测试的条件选择器，使用上游相同测试条件；正式结果与已保留的 231 个通过项目逐项对照。统计直接采用各测试目标的退出码，不以预期失败清单抵消失败。

完整 baseline 在目标链路完成后统一执行；不以历史产物代替实际安装版本。

目标使用Supervisor/Worker两层抽象，所有Worker为普通应用UID，角色固定；executor仅执行线程安装额外seccomp，内存直接memfd，无probe或磁盘降级。部署必须卸载重装，从空库创建；不迁移旧进程记录。角色重构的针对性检查与全部 baseline 的统一验收见 [交付与验收](../../docs/development/delivery.md)。
