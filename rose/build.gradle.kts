import com.github.rosetta.gradle.ApeLink
import com.github.rosetta.gradle.CMakeBuild
import com.github.rosetta.gradle.ClangFormat
import com.github.rosetta.gradle.PrepareCosmocc
import com.github.rosetta.gradle.ProtocCpp
import java.util.Locale

plugins {
    base
    id("rosetta.toolchain")
}

val repository = rootProject.layout.projectDirectory
val cosmoccVersion = "4.0.2"
val cosmoccSha256 = "85b8c37a406d862e656ad4ec14be9f6ce474c1b436b9615e91a55208aced3f44"

val hostOs = providers.systemProperty("os.name").get().lowercase(Locale.ROOT)
val hostArch = providers.systemProperty("os.arch").get().lowercase(Locale.ROOT)
val protocClassifier = when {
    hostOs.contains("mac") && hostArch in setOf("aarch64", "arm64") -> "osx-aarch_64"
    hostOs.contains("mac") && hostArch in setOf("amd64", "x86_64") -> "osx-x86_64"
    hostOs.contains("linux") && hostArch in setOf("amd64", "x86_64") -> "linux-x86_64"
    hostOs.contains("linux") && hostArch in setOf("aarch64", "arm64") -> "linux-aarch_64"
    hostOs.contains("windows") && hostArch in setOf("amd64", "x86_64") -> "windows-x86_64"
    else -> throw GradleException("不支持的 protoc 宿主平台：$hostOs/$hostArch")
}

val cosmoccDist = configurations.dependencyScope("cosmoccDist")
val cosmoccArchive = configurations.resolvable("cosmoccArchive") {
    extendsFrom(cosmoccDist.get())
    isTransitive = false
}

val vcpkgRootDep = configurations.dependencyScope("vcpkgRootDep")
val vcpkgRootStamp = configurations.resolvable("vcpkgRootStamp") {
    extendsFrom(vcpkgRootDep.get())
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("vcpkg-root"))
}

val protocDist = configurations.dependencyScope("protocDist")
val protocExe = configurations.resolvable("protocExe") {
    extendsFrom(protocDist.get())
    isTransitive = false
}

val protoWktDist = configurations.dependencyScope("protoWktDist")
val protoWktJars = configurations.resolvable("protoWktJars") {
    extendsFrom(protoWktDist.get())
    isTransitive = false
}

dependencies {
    cosmoccDist("cosmopolitan:cosmocc:$cosmoccVersion@zip")
    vcpkgRootDep(project(":"))
    protocDist(
        "com.google.protobuf:protoc:${libs.versions.protobufJava.get()}:$protocClassifier@exe",
    )
    protoWktDist(libs.protobuf.java)
}

val prepareCosmocc = tasks.register<PrepareCosmocc>("prepareCosmocc") {
    group = "build"
    description = "Verify and unpack the pinned cosmocc APE toolchain."
    archive.from(cosmoccArchive)
    sha256.set(cosmoccSha256)
    outputDirectory.set(layout.buildDirectory.dir("cosmocc/$cosmoccVersion"))
    stampFile.set(layout.buildDirectory.file("cosmocc/$cosmoccVersion.stamp"))
}

val generateProtos = tasks.register<ProtocCpp>("generateProtos") {
    group = "build"
    description = "Generate C++ protobuf sources for rose."
    protocExecutable.from(protocExe)
    wellKnownProtoJars.from(protoWktJars)
    protoRoot.set(repository.dir("proto/src/main/proto"))
    protoFiles.set(
        listOf(
            "rosetta/hosted/bindings.proto",
            "rosetta/hosted/trace.proto",
            "rosetta/runsc/runsc.proto",
        ),
    )
    descriptorGoSource.set(
        repository.file(
            "3rdparty/gvisor/sandboxexec/proto/sandbox_options_go_proto/sandbox_options.pb.go",
        ),
    )
    descriptorGoConst.set("file_sandboxexec_proto_sandbox_options_proto_rawDesc")
    descriptorProtoPath.set("sandboxexec/proto/sandbox_options.proto")
    outputDirectory.set(layout.buildDirectory.dir("generated/proto"))
}

val gitRevision = providers.exec {
    commandLine("git", "-C", repository.asFile.path, "rev-parse", "HEAD")
    isIgnoreExitValue = true
}.standardOutput.asText.map { it.trim().ifEmpty { "unknown" } }

val gitDirty = providers.exec {
    commandLine("git", "-C", repository.asFile.path, "status", "--porcelain")
    isIgnoreExitValue = true
}.standardOutput.asText.map { it.trim().isNotEmpty() }

val roseRevision = gitRevision.zip(gitDirty) { rev, dirty ->
    if (rev != "unknown" && dirty) "$rev-dirty" else rev
}

val versionDir = layout.buildDirectory.dir("generated/version")
val generateVersion = tasks.register("generateVersion") {
    group = "build"
    description = "Generate rose_version.h with the repository git revision."
    inputs.property("revision", roseRevision)
    val headerFile = versionDir.map { it.file("rose_version.h") }
    outputs.file(headerFile)
    doLast {
        val out = headerFile.get().asFile
        out.parentFile.mkdirs()
        val content = """
            #pragma once

            inline constexpr const char* kRoseGitRevision = "${roseRevision.get()}";
        """.trimIndent() + "\n"
        if (!out.isFile || out.readText() != content) {
            out.writeText(content)
        }
    }
}

val roseSources = fileTree(layout.projectDirectory) {
    include(
        "src/**/*.h",
        "src/**/*.c",
        "src/**/*.hpp",
        "src/**/*.cpp",
        "tests/**/*.hpp",
        "tests/**/*.cpp",
    )
}

fun registerArchBuild(taskName: String, arch: String, triplet: String) =
    tasks.register<CMakeBuild>(taskName) {
        group = "build"
        description = "Build rose and its host test ELF for $arch using cosmocc + vcpkg."
        dependsOn(generateProtos, generateVersion)
        sourceDirectory.set(layout.projectDirectory)
        buildDirectory.set(layout.buildDirectory.dir("cmake/$arch"))
        toolchainFile.set(repository.file("cmake/vcpkg/toolchains/cosmo-$arch.cmake"))
        vcpkgStamp.from(vcpkgRootStamp)
        vcpkgTriplet.set(triplet)
        vcpkgOverlayTriplets.set(repository.dir("cmake/vcpkg/triplets"))
        vcpkgOverlayPorts.set(repository.dir("cmake/vcpkg/overlay-ports"))
        cosmoccStamp.set(prepareCosmocc.flatMap { it.stampFile })
        definitions.put("CMAKE_BUILD_TYPE", "MinSizeRel")
        definitions.put(
            "ROSE_GENERATED_PROTO_DIR",
            generateProtos.flatMap { it.outputDirectory }.map { it.asFile.absolutePath },
        )
        definitions.put(
            "ROSE_GENERATED_VERSION_DIR",
            versionDir.map { it.asFile.absolutePath },
        )
        targets.addAll("rose_bin", "rose_tests")
        inputs.files(
            roseSources,
            layout.projectDirectory.file("CMakeLists.txt"),
            layout.projectDirectory.file("vcpkg.json"),
            generateProtos.flatMap { it.outputDirectory },
            generateVersion.map { it.outputs.files },
            repository.dir("cmake/vcpkg/toolchains").asFileTree,
        ).withPathSensitivity(PathSensitivity.RELATIVE)
        outputs.files(
            layout.buildDirectory.file("cmake/$arch/rose.elf"),
            layout.buildDirectory.file("cmake/$arch/rose_tests.elf"),
        )
    }

val buildX64 = registerArchBuild("buildX64", "x86_64", "x64-cosmo")
val buildArm64 = registerArchBuild("buildArm64", "aarch64", "arm64-cosmo")

val linkApe = tasks.register<ApeLink>("linkApe") {
    group = "build"
    description = "Fuse x86_64 and aarch64 ELFs into the single Fat APE rose executable."
    dependsOn(buildX64, buildArm64)
    cosmoccStamp.set(prepareCosmocc.flatMap { it.stampFile })
    x64Binary.set(layout.buildDirectory.file("cmake/x86_64/rose.elf"))
    arm64Binary.set(layout.buildDirectory.file("cmake/aarch64/rose.elf"))
    outputBinary.set(layout.buildDirectory.file("bin/rose"))
}

val linkTestApe = tasks.register<ApeLink>("linkTestApe") {
    group = "verification"
    description = "Fuse x86_64 and aarch64 test ELFs into the Fat APE host test runner."
    dependsOn(buildX64, buildArm64)
    cosmoccStamp.set(prepareCosmocc.flatMap { it.stampFile })
    x64Binary.set(layout.buildDirectory.file("cmake/x86_64/rose_tests.elf"))
    arm64Binary.set(layout.buildDirectory.file("cmake/aarch64/rose_tests.elf"))
    outputBinary.set(layout.buildDirectory.file("bin/rose-tests"))
}

val test = tasks.register<Exec>("test") {
    group = "verification"
    description = "Run the rose GoogleTest suite as a Fat APE binary on the host."
    dependsOn(linkTestApe, linkApe)
    val runner = linkTestApe.flatMap { it.outputBinary }
    val roseBinary = linkApe.flatMap { it.outputBinary }
    inputs.file(runner).withPathSensitivity(PathSensitivity.NONE)
    inputs.file(roseBinary).withPathSensitivity(PathSensitivity.NONE)
    doFirst {
        environment("ROSE_TEST_BINARY", roseBinary.get().asFile.absolutePath)
        val path = runner.get().asFile.absolutePath
        if (hostOs.contains("windows")) {
            commandLine(path)
        } else {
            commandLine("/bin/sh", path)
        }
    }
}

val clangFormatCheck = tasks.register<ClangFormat>("clangFormatCheck") {
    group = "verification"
    description = "Verify C/C++ formatting in rose with the NDK clang-format."
    sources.from(roseSources)
    styleFile.set(repository.file(".clang-format"))
    checkOnly.set(true)
}

val clangFormat = tasks.register<ClangFormat>("clangFormat") {
    group = "formatting"
    description = "Format C/C++ sources in rose with the NDK clang-format."
    sources.from(roseSources)
    styleFile.set(repository.file(".clang-format"))
    checkOnly.set(false)
}

configurations.consumable("rosePayload") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("rose-payload"))
    outgoing.artifact(linkApe.flatMap { it.outputBinary })
}

tasks.named("assemble") { dependsOn(linkApe) }
tasks.named("check") { dependsOn(clangFormatCheck, test) }
