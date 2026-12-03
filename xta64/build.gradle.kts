import com.github.rosetta.gradle.CargoExec
import com.github.rosetta.gradle.Xta64Payload

// x64 兼容层：Box64 兼容层与 Rust 加载器链接成 guest 内的 `boot`，连同配置与许可证组成 payload，
// 经 xta64Payload 配置交给 :core 的运行资源。它装载的 AArch64 glibc 闭包由 :sysroot 提供。
plugins {
    base
}

val repository = rootProject.layout.projectDirectory

val payload = tasks.register<Xta64Payload>("payload") {
    group = "build"
    description = "Build the xta64 loader and assemble its configuration and license."
    box64.set(repository.dir("3rdparty/box64"))
    loaderSources.from(
        repository.dir("3rdparty/box64").asFileTree.matching { exclude(".git") },
        layout.projectDirectory.asFileTree.matching { exclude("build/**") },
        repository.dir("contracts/shim-abi").asFileTree,
        repository.files("Cargo.toml", "Cargo.lock", ".cargo/config.toml", "rust-toolchain.toml"),
    )
    workspace.set(repository)
    outputDirectory.set(layout.buildDirectory.dir("payload"))
}

configurations.consumable("xta64Payload") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("xta64-payload"))
    outgoing.artifact(payload.flatMap { it.outputDirectory })
}

// xta64 是 guest 内的 aarch64 Linux 程序；构建脚本同时验证 Box64 绑定与 CMake 接入。
val clippy = tasks.register<CargoExec>("clippy") {
    group = "verification"
    description = "Clippy for the xta64 guest loader."
    zig.set(true)
    // 与 xta64-build 相同的编译参数，检查与构建共用同一份构建脚本输出。
    environment("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS", "-C relocation-model=static")
    args("clippy", "--package", "xta64", "--profile", "xta64", "--features", "loader")
    args("--target", "aarch64-unknown-linux-gnu", "--locked", "--all-targets")
    args("--", "-D", "warnings")
}
tasks.named("check") { dependsOn(clippy) }
