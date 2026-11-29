import com.github.rosetta.gradle.SysrootPayload

// 公共 AArch64 sysroot：一份 glibc、动态加载器与 libgcc，连同许可证与 SHA256SUMS 组成 payload，
// 经 sysrootPayload 配置交给 :core 的运行资源，guest 中位于 /mnt/asl/sysroot/。
plugins {
    base
}

val debian = configurations.dependencyScope("debian")
val debianPackages = configurations.resolvable("debianPackages") {
    extendsFrom(debian.get())
    isTransitive = false
}
dependencies {
    debian("debian:glibc:2.44-2") {
        artifact {
            name = "libc6"
            extension = "deb"
        }
    }
    debian("debian:gcc-16:16.2.0-3") {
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

val payload = tasks.register<SysrootPayload>("payload") {
    group = "build"
    description = "Extract the shared AArch64 glibc closure and its licenses."
    packages.from(debianPackages)
    sha256.putAll(packageSha256)
    members.putAll(packageMembers)
    outputDirectory.set(layout.buildDirectory.dir("payload"))
}

configurations.consumable("sysrootPayload") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("sysroot-payload"))
    outgoing.artifact(payload.flatMap { it.outputDirectory })
}
