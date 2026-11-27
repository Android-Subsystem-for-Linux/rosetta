import com.github.rosetta.gradle.CargoExec
import com.github.rosetta.gradle.Xta64Payload

// x64 兼容层：Box64 兼容层与 Rust 加载器链接成 guest 内的 `boot`，连同它装载的 Debian arm64
// glibc 闭包组成 payload，经 xta64Payload 配置交给 :core 的运行资源。
plugins {
    base
}

val repository = rootProject.layout.projectDirectory

val runtime = configurations.dependencyScope("runtime")
val runtimePackages = configurations.resolvable("runtimePackages") {
    extendsFrom(runtime.get())
    isTransitive = false
}
dependencies {
    runtime("debian:glibc:2.44-2") {
        artifact {
            name = "libc6"
            extension = "deb"
        }
    }
    runtime("debian:gcc-16:16.2.0-3") {
        artifact {
            name = "libgcc-s1"
            extension = "deb"
        }
        artifact {
            name = "gcc-16-base"
            extension = "deb"
        }
    }
}
val packageSha256 = mapOf(
    "libc6-2.44-2.deb" to "e00a9157ce5b3dce34f1b907d013245b55849c3d0918db7ec6002d4f06fb4bba",
    "libgcc-s1-16.2.0-3.deb" to "0b64848c56954c919709a045dc77972d5787922e3585795bfe2fcb1009647bad",
    "gcc-16-base-16.2.0-3.deb" to
        "c9c21cce3ac88d1e8bcf1b990c9589cb6ed7cf4cfb84d6eb7efd35a79896251a",
)
val glibcLibraries = listOf(
    "ld-linux-aarch64.so.1", "libc.so.6", "libdl.so.2", "libm.so.6", "libmvec.so.1",
    "libnss_dns.so.2", "libnss_files.so.2", "libpthread.so.0", "libresolv.so.2",
    "librt.so.1", "libutil.so.1",
)
val packageMembers = buildMap {
    val multiarch = "usr/lib/aarch64-linux-gnu"
    for (library in glibcLibraries) put("libc6-2.44-2.deb!$multiarch/$library", "lib/$library")
    put("libc6-2.44-2.deb!usr/share/doc/libc6/copyright", "licenses/libc6")
    put("libgcc-s1-16.2.0-3.deb!$multiarch/libgcc_s.so.1", "lib/libgcc_s.so.1")
    put("gcc-16-base-16.2.0-3.deb!usr/share/doc/gcc-16-base/copyright", "licenses/libgcc")
}

val payload = tasks.register<Xta64Payload>("payload") {
    group = "build"
    description = "Build the xta64 loader and assemble its runtime libraries."
    packages.from(runtimePackages)
    sha256.putAll(packageSha256)
    members.putAll(packageMembers)
    box64.set(repository.dir("third_party/box64"))
    loaderSources.from(
        repository.dir("third_party/box64").asFileTree.matching { exclude(".git") },
        layout.projectDirectory.asFileTree.matching { exclude("build/**") },
        repository.dir("shim/abi").asFileTree,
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
    // 与 xta64-build 相同的编译参数，检查与构建共用同一份构建脚本输出。
    environment("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS", "-C relocation-model=static")
    args("clippy", "--package", "xta64", "--profile", "xta64", "--features", "loader")
    args("--target", "aarch64-unknown-linux-gnu", "--locked", "--all-targets")
    args("--", "-D", "warnings")
}
tasks.named("check") { dependsOn(clippy) }
