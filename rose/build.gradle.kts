import com.github.rosetta.gradle.ApeLink
import com.github.rosetta.gradle.CMakeBuild
import com.github.rosetta.gradle.ClangFormat
import com.github.rosetta.gradle.GitRevision
import com.github.rosetta.gradle.PrepareCosmocc
import com.github.rosetta.gradle.PrepareVcpkg
import com.github.rosetta.gradle.ProtocDescriptor
import com.github.rosetta.gradle.VcpkgHostTools
import java.io.File
import java.util.Locale
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskProvider

plugins {
    base
    id("rosetta.toolchain")
}

val repository = rootProject.layout.projectDirectory
val cosmoccVersion = "4.0.2"
val cosmoccSha256 = "85b8c37a406d862e656ad4ec14be9f6ce474c1b436b9615e91a55208aced3f44"

val hostOs = providers.systemProperty("os.name").get().lowercase(Locale.ROOT)
val hostArch = providers.systemProperty("os.arch").get().lowercase(Locale.ROOT)
val isMac = hostOs.contains("mac")
val isArm = hostArch in setOf("aarch64", "arm64")
val isWindows = hostOs.contains("windows")

// Windows 上 npm/tsc/protoc 插件是 .cmd 包装脚本、qjsc 是 .exe；Java 的 ProcessBuilder
// 只按真实文件名启动进程，Unix 上的无扩展名脚本在这里不能复用。
val npmExe = if (isWindows) "npm.cmd" else "npm"
val nodeExe = if (isWindows) "node.exe" else "node"
val tscExe = if (isWindows) "node_modules/.bin/tsc.cmd" else "node_modules/.bin/tsc"
val tsPluginExe = if (isWindows) {
    "node_modules/.bin/protoc-gen-ts.cmd"
} else {
    "node_modules/.bin/protoc-gen-ts"
}
val qjscExe = if (isWindows) "qjsc.exe" else "qjsc"

// vcpkg 宿主 triplet 决定 qjsc 用哪个本地编译器构建；字节码格式与目标库同版本，可跨架构使用。
val hostTriplet = when {
    isMac && isArm -> "arm64-osx"
    isMac -> "x64-osx"
    isWindows -> "x64-windows"
    isArm -> "arm64-linux"
    else -> "x64-linux"
}

val protocClassifier = when {
    isMac && isArm -> "osx-aarch_64"
    isMac -> "osx-x86_64"
    isWindows -> "windows-x86_64"
    isArm -> "linux-aarch_64"
    else -> "linux-x86_64"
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

val roseRevisionFile = layout.buildDirectory.file("generated/rose-revision.txt")
val writeRevision = tasks.register<GitRevision>("writeRevision") {
    gitDirectory.set(repository)
    revisionFile.set(roseRevisionFile)
}

val protocDescriptor = tasks.register<ProtocDescriptor>("protocDescriptor") {
    group = "build"
    description = "Generate TypeScript protobuf classes from proto/src/main/proto."
    dependsOn(npmInstall)
    protocExecutable.from(protocExe)
    wellKnownProtoJars.from(protoWktJars)
    protoRoot.set(repository.dir("proto/src/main/proto"))
    protoFiles.set(
        listOf(
            "rosetta/hosted/bindings.proto",
            "rosetta/hosted/executor.proto",
            "rosetta/hosted/stream.proto",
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
    tsPlugin.set(layout.projectDirectory.file(tsPluginExe))
    tsOut.set(layout.buildDirectory.dir("generated/proto"))
}

val npmInstall = tasks.register<Exec>("npmInstall") {
    group = "build"
    description = "Install the pinned TypeScript toolchain and runtime dependencies."
    workingDir = layout.projectDirectory.asFile
    commandLine(npmExe, "ci", "--no-audit", "--no-fund")
    inputs.files("package.json", "package-lock.json").withPathSensitivity(PathSensitivity.RELATIVE)
    outputs.dir("node_modules")
}

fun registerBundle(taskName: String, name: String, entry: String) = tasks.register<Exec>(taskName) {
    group = "build"
    description = "Bundle $entry into a single ESM file for qjsc."
    dependsOn(protocDescriptor, writeRevision)
    val output = layout.buildDirectory.file("ts/$name.js")
    inputs.files(fileTree(".") { include("ts/**/*.ts", "tests/**/*.ts") })
        .withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.file("scripts/build.mjs").withPathSensitivity(PathSensitivity.NONE)
    inputs.dir(protocDescriptor.flatMap { it.tsOut }).withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.file(roseRevisionFile).withPathSensitivity(PathSensitivity.NONE)
    outputs.file(output)
    workingDir = layout.projectDirectory.asFile
    doFirst {
        commandLine(
            nodeExe,
            "scripts/build.mjs",
            "--entry",
            entry,
            "--out",
            output.get().asFile.absolutePath,
            "--revision-file",
            roseRevisionFile.get().asFile.absolutePath,
        )
    }
}

val bundleMain = registerBundle("bundleMain", "main", "ts/main.ts")
val bundleTests = registerBundle("bundleTests", "tests", "tests/run.ts")

val installHostTools = tasks.register<VcpkgHostTools>("installHostTools") {
    group = "build"
    description = "Install the host qjsc used to compile TypeScript bundles."
    vcpkgStamp.from(vcpkgRootStamp)
    triplet.set(hostTriplet)
    ports.set(listOf("quickjs-ng"))
    binaryCache.set(
        File(System.getProperty("user.home"), ".gradle/caches/rosetta-vcpkg/archives").absolutePath,
    )
    installRoot.set(layout.buildDirectory.dir("host-vcpkg"))
}

fun registerBytecode(taskName: String, name: String, bundle: TaskProvider<Exec>) =
    tasks.register<Exec>(taskName) {
        group = "build"
        description = "Compile the $name bundle into a QuickJS bytecode C array."
        dependsOn(bundle, installHostTools)
        val qjsc = layout.buildDirectory.file("host-vcpkg/$hostTriplet/tools/quickjs-ng/$qjscExe")
        val input = bundle.map { it.outputs.files.singleFile }
        val output = layout.buildDirectory.file("generated/bytecode/$name.c")
        inputs.file(input).withPathSensitivity(PathSensitivity.NONE)
        inputs.file(qjsc).withPathSensitivity(PathSensitivity.NONE)
        outputs.file(output)
        doFirst {
            commandLine(
                qjsc.get().asFile.absolutePath,
                "-m",
                "-s",
                "-M",
                "rose:sys",
                "-M",
                "rose:h2",
                "-M",
                "rose:npipe",
                "-N",
                if (name == "main") "rose_bundle" else "rose_test_bundle",
                "-o",
                output.get().asFile.absolutePath,
                input.get().absolutePath,
            )
        }
    }

val compileBytecode = registerBytecode("bytecodeMain", "main", bundleMain)
val compileTestBytecode = registerBytecode("bytecodeTests", "tests", bundleTests)

val roseNativeSources = fileTree(layout.projectDirectory) {
    include("native/**/*.h", "native/**/*.c", "native/**/*.cpp")
}

fun registerArchBuild(taskName: String, arch: String, triplet: String) =
    tasks.register<CMakeBuild>(taskName) {
        group = "build"
        description = "Build the rose APE ELF and its host test runner for $arch."
        dependsOn(compileBytecode, compileTestBytecode)
        sourceDirectory.set(layout.projectDirectory)
        buildDirectory.set(layout.buildDirectory.dir("cmake/$arch"))
        toolchainFile.set(repository.file("cmake/vcpkg/toolchains/cosmo-$arch.cmake"))
        vcpkgStamp.from(vcpkgRootStamp)
        vcpkgTriplet.set(triplet)
        vcpkgOverlayTriplets.set(repository.dir("cmake/vcpkg/triplets"))
        cosmoccStamp.set(prepareCosmocc.flatMap { it.stampFile })
        definitions.put("CMAKE_BUILD_TYPE", "MinSizeRel")
        definitions.put(
            "ROSE_BUNDLE_SOURCE",
            compileBytecode.map { it.outputs.files.singleFile.absolutePath },
        )
        definitions.put(
            "ROSE_TEST_BUNDLE_SOURCE",
            compileTestBytecode.map { it.outputs.files.singleFile.absolutePath },
        )
        targets.addAll("rose_bin", "rose_tests")
        inputs.files(
            // definitions 里只放了字节码文件路径；必须把内容也声明成输入，否则改动 TS
            // 后 CMake 任务仍是 UP-TO-DATE，链接进 APE 的还是旧字节码。
            layout.buildDirectory.file("generated/bytecode/main.c"),
            layout.buildDirectory.file("generated/bytecode/tests.c"),
            roseNativeSources,
            layout.projectDirectory.file("CMakeLists.txt"),
            layout.projectDirectory.file("vcpkg.json"),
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
    description = "Run the rose test APE on the host."
    dependsOn(linkTestApe)
    val runner = linkTestApe.flatMap { it.outputBinary }
    inputs.file(runner).withPathSensitivity(PathSensitivity.NONE)
    doFirst {
        val path = runner.get().asFile.absolutePath
        if (isWindows) commandLine(path) else commandLine("/bin/sh", path)
    }
}

val typecheck = tasks.register<Exec>("typecheck") {
    group = "verification"
    description = "Type-check the TypeScript layer with the pinned compiler."
    dependsOn(npmInstall, protocDescriptor)
    inputs.files(fileTree(".") { include("ts/**/*.ts", "tests/**/*.ts", "tsconfig.json") })
    workingDir = layout.projectDirectory.asFile
    commandLine(tscExe, "--noEmit")
}

val clangFormatCheck = tasks.register<ClangFormat>("clangFormatCheck") {
    group = "verification"
    description = "Verify C/C++ formatting in rose with the NDK clang-format."
    sources.from(roseNativeSources)
    styleFile.set(repository.file(".clang-format"))
    checkOnly.set(true)
}

val clangFormat = tasks.register<ClangFormat>("clangFormat") {
    group = "formatting"
    description = "Format C/C++ sources in rose with the NDK clang-format."
    sources.from(roseNativeSources)
    styleFile.set(repository.file(".clang-format"))
    checkOnly.set(false)
}

configurations.consumable("rosePayload") {
    attributes.attribute(Usage.USAGE_ATTRIBUTE, objects.named("rose-payload"))
    outgoing.artifact(linkApe.flatMap { it.outputBinary })
}

tasks.named("assemble") { dependsOn(linkApe) }
tasks.named("check") { dependsOn(clangFormatCheck, test, typecheck) }
