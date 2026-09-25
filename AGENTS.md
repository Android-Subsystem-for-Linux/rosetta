# 仓库协作约定

- 优先构建和验证 arm64；`rose` 与 `x64loader` 是预留目录。
- `core` 负责 Go 与 gVisor 接入，`workers` 负责 Android Service 进程，`a64shim` 负责直接原生交互。
- Go 只能调用 `a64shim` 的 C ABI。Rust/C FFI 收敛在 `a64shim/src/cbinding.rs` 和 `a64shim/src/binding.rs`。
- gVisor 接入补丁保持最小，并分别提交；`binfmt` 与 `xattr` 的具体实现放在 gVisor 树外。
- 沿用上游 systrap 的消息与寄存器布局，不自建替代协议。
- 未经明确要求，不发布或推送第三方分支。
