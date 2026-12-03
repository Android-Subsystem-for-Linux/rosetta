import com.github.rosetta.gradle.CMakeBuild
import com.github.rosetta.gradle.CMakeScript
import com.github.rosetta.gradle.DebianSysroot

// winsys 负责 Android 宿主渲染库（libgfxstream_backend.so）与 Linux ARM64 客体图形包
// （winsys-guest-bundle），在任意宿主平台通过固定 Debian ARM64 sysroot 与 LLVM 18.1.8 自动交叉编译。
plugins {
    base
}

val repository = rootProject.layout.projectDirectory
val vcpkgRootDep = configurations.dependencyScope("vcpkgRootDep")
val vcpkgRootStamp = configurations.resolvable("vcpkgRootStamp") {
    extendsFrom(vcpkgRootDep.get())
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("vcpkg-root"))
}
val debianGuest = configurations.dependencyScope("debianGuest")
val debianGuestPackages = configurations.resolvable("debianGuestPackages") {
    extendsFrom(debianGuest.get())
    isTransitive = false
}

data class DebSpec(
    val pool: String,
    val source: String,
    val pkg: String,
    val version: String,
    val sha256: String,
) {
    val cachedName: String get() = "$pkg-$version-$pool.deb"
}

val guestSysrootSpecs = listOf(
    DebSpec(
        "g",
        "glibc",
        "libc6",
        "2.37-17",
        "ca638fc30b790f17f6ee7c4930021f599305884f245c534d9a7832caebf66d67",
    ),
    DebSpec(
        "g",
        "glibc",
        "libc6-dev",
        "2.37-17",
        "baaae94474b4ff381be6d9d64d54d9bd1dae99d8f1b352149bb2d6d108fa747d",
    ),
    DebSpec(
        "l",
        "linux",
        "linux-libc-dev",
        "6.1.82-1",
        "ad584fd057d7da140279a564dfed29733f54204c91d00cc9876fe556e2a89591",
    ),
    DebSpec(
        "g",
        "gcc-14",
        "libgcc-s1",
        "14-20240330-1",
        "369cc26aba4485be7e0b0e20a1484a4ecb88a29b3c22e2940afb4b74efd465be",
    ),
    DebSpec(
        "g",
        "gcc-13",
        "libgcc-13-dev",
        "13.2.0-23",
        "38b59f3210f287489aaafc951a7a35e00c193b91514aa94d2b26cc12f7cd8cab",
    ),
    DebSpec(
        "l",
        "llvm-toolchain-18",
        "libc++1-18",
        "18.1.3-1",
        "970cbe031bc5f1312247069da0f2fbecb67873219100cc8e95e5eba100be0a1b",
    ),
    DebSpec(
        "l",
        "llvm-toolchain-18",
        "libc++-18-dev",
        "18.1.3-1",
        "1992c3b99dfbaeca909cc4e7ea998241d4950742f5ebb5738474053859441bbf",
    ),
    DebSpec(
        "l",
        "llvm-toolchain-18",
        "libc++abi1-18",
        "18.1.3-1",
        "8498b93087f4fff45b67cbe38b402311777dde62ff719368ada80c50f306c0a6",
    ),
    DebSpec(
        "l",
        "llvm-toolchain-18",
        "libc++abi-18-dev",
        "18.1.3-1",
        "96882818431a0f2187c3c9b1012deda3e6d922820d6e262f1d07f8bd91ce021b",
    ),
    DebSpec(
        "l",
        "llvm-toolchain-18",
        "libunwind-18",
        "18.1.3-1",
        "b0e34271cf3503af66038aaa735b541b99c82490c7605dbcde7ca0a73a0aa5f3",
    ),
    DebSpec(
        "l",
        "llvm-toolchain-18",
        "libunwind-18-dev",
        "18.1.3-1",
        "d7c347fc5a6e3bcb8cb66763307bbd877e06b6790aea2a8673fd679c2197e1de",
    ),
    DebSpec(
        "w",
        "wlroots",
        "libwlroots-dev",
        "0.17.1-2.1",
        "f4fed52b620d7b9dc666a0bfc1995b80405cc42821ac15b17e25ae7779f2bf9b",
    ),
    DebSpec(
        "w",
        "wlroots",
        "libwlroots12t64",
        "0.17.1-2.1",
        "a7882b6e2f2ea85cc7f37592f0b03d7dac693e7c970708b018c08ba1c270652b",
    ),
    DebSpec(
        "w",
        "wayland",
        "libwayland-dev",
        "1.22.0-2.1+b1",
        "be91333410d2c8cb6418a58c845cdaf3c68ad1827cfbb8f62bfdeee259c7a643",
    ),
    DebSpec(
        "w",
        "wayland",
        "libwayland-server0",
        "1.22.0-2.1+b1",
        "742a799dd60f94764ed7c283122bb8d59949fb12ed385d695dd6eb8348a6417b",
    ),
    DebSpec(
        "p",
        "pixman",
        "libpixman-1-dev",
        "0.42.2-1+b1",
        "aea7508d4cb9292137ceeeaae8b789fdc6b60e0eae2ad292a1830374bc09d6d7",
    ),
    DebSpec(
        "p",
        "pixman",
        "libpixman-1-0",
        "0.42.2-1+b1",
        "478e58054a0102906a6dab3d54728b2d7c59237b46cb9d9d45ab4db5cdd95ae7",
    ),
    DebSpec(
        "libx",
        "libxkbcommon",
        "libxkbcommon-dev",
        "1.6.0-1",
        "e235c2937d75f4623bbdfabb4ab7b82c879afab9846f95b374ab9d56b37e464b",
    ),
    DebSpec(
        "libx",
        "libxkbcommon",
        "libxkbcommon0",
        "1.6.0-1",
        "c6b781c32216295b062951110cb8dc2d456ecea44d6c8b4dfc9380b67be33b40",
    ),
    DebSpec(
        "libd",
        "libdrm",
        "libdrm-dev",
        "2.4.120-2",
        "ed0af848cb587e5a97959c7cbcb27ec4faf543521ae88312a3ec33c009283f67",
    ),
    DebSpec(
        "libd",
        "libdrm",
        "libdrm2",
        "2.4.120-2",
        "27abc465e1469b9c8e70bc6a8f02969027ef54dc020aa9d7d238c1346e32bb86",
    ),
)

dependencies {
    vcpkgRootDep(project(":"))
    for (spec in guestSysrootSpecs) {
        debianGuest("debian-winsys:${spec.source}:${spec.version}") {
            artifact {
                name = spec.pkg
                classifier = spec.pool
                extension = "deb"
            }
        }
    }
}

val guestSysrootDir = layout.buildDirectory.dir("guest-sysroot")
val guestSysroot = tasks.register<DebianSysroot>("guestSysroot") {
    group = "build"
    description = "Verify and unpack the pinned Debian ARM64 sysroot and libc++ 18 runtime."
    packages.from(debianGuestPackages)
    sha256.putAll(guestSysrootSpecs.associate { it.cachedName to it.sha256 })
    outputDirectory.set(guestSysrootDir)
}

val androidRendererDir = layout.buildDirectory.dir("android-arm64")
val androidRenderer = tasks.register<CMakeBuild>("androidRenderer") {
    group = "build"
    description = "Build the Android gfxstream host renderer with the out-of-tree window bridge."
    sourceDirectory.set(layout.projectDirectory)
    buildDirectory.set(androidRendererDir)
    android.set(true)
    rust.set(true)
    bazel.set(true)
    definitions.put("CMAKE_BUILD_TYPE", "Release")
    inputs.files(
        "CMakeLists.txt",
        "Cargo.toml",
        "src/lib.rs",
        "src/bionic26.rs",
        "native/android/renderer.cmake",
        "native/android/link.cmake.in",
        "native/android/ndk-module.in",
        "native/android/android_window_bridge.h",
        "native/android/android_window_bridge.cpp",
        repository.file("Cargo.toml"),
        repository.file("Cargo.lock"),
        repository.file("rust-toolchain.toml"),
    )
    inputs.files(
        repository.dir("3rdparty/gfxstream").asFileTree.matching { exclude(".git", "bazel-*") },
    ).withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.property("ndkVersion", providers.gradleProperty("ndkVersion"))
    inputs.property("minSdk", providers.gradleProperty("androidMinSdk"))
    inputs.property("cmakeVersion", providers.gradleProperty("cmakeVersion"))
    outputs.dir(androidRendererDir.map { it.dir("out") })
    outputs.file(androidRendererDir.map { it.file("libgfxstream_backend.so") })
}

configurations.consumable("androidRendererOutput") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("winsys-android-renderer"))
    outgoing.artifact(androidRendererDir.map { it.dir("out") }) {
        builtBy(androidRenderer)
    }
}

val guestToolchainDir = layout.buildDirectory.dir("guest-toolchain")
val prepareGuestToolchain = tasks.register<CMakeScript>("prepareGuestToolchain") {
    group = "build"
    description = "Configure NDK LLVM and repo Rust toolchains for Linux ARM64 cross-builds."
    dependsOn(guestSysroot)
    bazel.set(true)
    ndkLlvm.set(true)
    rust.set(true)
    script.set(layout.projectDirectory.file("native/guest/prepare-toolchain.cmake"))
    definitions.put(
        "WINSYS_GFXSTREAM_MODULE",
        repository.file("3rdparty/gfxstream/MODULE.bazel").asFile.absolutePath,
    )
    definitions.put("WINSYS_GUEST_SYSROOT", guestSysrootDir.map { it.asFile.absolutePath })
    definitions.put("WINSYS_OUTPUT_DIR", guestToolchainDir.map { it.asFile.absolutePath })
    inputs.file(repository.file("3rdparty/gfxstream/MODULE.bazel"))
        .withPathSensitivity(PathSensitivity.NONE)
    inputs.file(repository.file("rust-toolchain.toml"))
        .withPathSensitivity(PathSensitivity.NONE)
    inputs.files(
        "native/guest/llvm-module.in",
        "native/guest/aarch64-linux-gnu.cmake.in",
    ).withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.property("ndkVersion", providers.gradleProperty("ndkVersion"))
    inputs.dir(guestSysrootDir).withPathSensitivity(PathSensitivity.RELATIVE)
    outputs.dir(guestToolchainDir)
}

val guestGraphicsBuildDir = layout.buildDirectory.dir("guest-arm64")
val guestGraphicsBundleDir = guestGraphicsBuildDir.map { it.dir("bundle") }
val guestGraphics = tasks.register<CMakeBuild>("guestGraphics") {
    group = "build"
    description = "Cross-compile and verify the Linux ARM64 guest graphics bundle."
    dependsOn(prepareGuestToolchain)
    sourceDirectory.set(layout.projectDirectory)
    buildDirectory.set(guestGraphicsBuildDir)
    rust.set(true)
    bazel.set(true)
    vcpkgStamp.from(vcpkgRootStamp)
    vcpkgTriplet.set("arm64-linux-gnu")
    vcpkgOverlayTriplets.set(repository.dir("cmake/vcpkg/triplets"))
    toolchainFile.set(guestToolchainDir.map { it.file("aarch64-linux-gnu.cmake") })
    definitions.put("CMAKE_BUILD_TYPE", "Release")
    definitions.put(
        "WINSYS_GUEST_TOOLCHAIN_CONFIG",
        guestToolchainDir.map { it.file("guest-toolchain.cmake").asFile.absolutePath },
    )
    targets.add("winsys-guest-bundle")
    inputs.files(
        "CMakeLists.txt",
        "Cargo.toml",
        "config.json",
        "vcpkg.json",
        "native/sources.cmake",
        "native/rust.cmake",
        "native/gfxstream.cmake",
        "native/bundle.cmake",
        "native/pack-bundle.cmake.in",
        repository.file("contracts/wayland/rosetta-gfxstream-unstable-v1.xml"),
        repository.file("contracts/proto/rosetta/display/display.proto"),
        repository.file("Cargo.toml"),
        repository.file("Cargo.lock"),
        repository.file("rust-toolchain.toml"),
        repository.file("LICENSE"),
    )
    inputs.files(
        fileTree("platform") { include("Cargo.toml", "build.rs", "src/**/*.rs") },
        fileTree("gfxstream") {
            include("Cargo.toml", "build.rs", "api.rs", "src/**/*.rs", "include/**/*.hpp")
        },
        fileTree("wlroots") {
            include("Cargo.toml", "build.rs", "wrapper.h", "exports.map", "src/**/*.rs")
        },
    ).withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.files(
        repository.dir("3rdparty/mobileglues").asFileTree.matching {
            exclude("**/.git", "**/.git/**")
        },
        repository.dir("3rdparty/gfxstream").asFileTree.matching { exclude(".git", "bazel-*") },
    ).withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.dir(guestSysrootDir).withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.dir(guestToolchainDir).withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.property("ndkVersion", providers.gradleProperty("ndkVersion"))
    inputs.property("cmakeVersion", providers.gradleProperty("cmakeVersion"))
    outputs.dir(guestGraphicsBundleDir)
}

configurations.consumable("guestGraphicsOutput") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("winsys-guest-graphics"))
    outgoing.artifact(guestGraphicsBundleDir) {
        builtBy(guestGraphics)
    }
}

val clippy = tasks.register<CMakeBuild>("clippy") {
    group = "verification"
    description = "Check all Linux ARM64 guest window crates against their pinned SDKs."
    dependsOn(prepareGuestToolchain)
    sourceDirectory.set(layout.projectDirectory)
    buildDirectory.set(layout.buildDirectory.dir("lint"))
    rust.set(true)
    bazel.set(true)
    vcpkgStamp.from(vcpkgRootStamp)
    vcpkgTriplet.set("arm64-linux-gnu")
    vcpkgOverlayTriplets.set(repository.dir("cmake/vcpkg/triplets"))
    toolchainFile.set(guestToolchainDir.map { it.file("aarch64-linux-gnu.cmake") })
    definitions.put("CMAKE_BUILD_TYPE", "Release")
    definitions.put(
        "WINSYS_GUEST_TOOLCHAIN_CONFIG",
        guestToolchainDir.map { it.file("guest-toolchain.cmake").asFile.absolutePath },
    )
    targets.add("winsys-clippy")
}
tasks.named("check") { dependsOn(clippy) }
