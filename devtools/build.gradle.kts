import com.github.rosetta.gradle.ApeLink
import com.github.rosetta.gradle.CMakeBuild
import com.github.rosetta.gradle.ClangFormat
import com.github.rosetta.gradle.GeneratedDirectory
import com.github.rosetta.gradle.GitRevision
import com.github.rosetta.gradle.NodeExec
import com.github.rosetta.gradle.PnpmExec
import com.github.rosetta.gradle.PrepareCosmocc
import java.util.Locale
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskProvider

plugins {
    id("rosetta.android.library")
    id("rosetta.toolchain")
    alias(libs.plugins.kotlin.serialization)
}

android {
    namespace = "com.github.rosetta.devtools"
}

val repository = rootProject.layout.projectDirectory
val cosmoccVersion = libs.versions.cosmocc.get()
val cosmoccSha256 = "85b8c37a406d862e656ad4ec14be9f6ce474c1b436b9615e91a55208aced3f44"
val pnpmPackage = "pnpm@12.22.0"

val hostOs = providers.systemProperty("os.name").get().lowercase(Locale.ROOT)
val isWindows = hostOs.contains("windows")
val qjscExe = if (isWindows) "qjsc.exe" else "qjsc"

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

dependencies {
    cosmoccDist(libs.cosmocc) {
        artifact {
            type = "zip"
            extension = "zip"
        }
    }
    vcpkgRootDep(project(":"))

    // Android 侧的 CLI 接入：Provider、runsc 会话与命令适配只经 core 的公开 AIDL。
    implementation(project(":core"))
    implementation(project(":proto"))
    implementation(libs.grpc.okhttp)
    implementation(libs.kotlinx.coroutines.core)
    implementation(libs.kotlinx.serialization.json)
}

val prepareCosmocc = tasks.register<PrepareCosmocc>("prepareCosmocc") {
    group = "build"
    description = "Verify and unpack the pinned cosmocc APE toolchain."
    archive.from(cosmoccArchive)
    sha256.set(cosmoccSha256)
    outputDirectory.set(layout.buildDirectory.dir("cosmocc/$cosmoccVersion"))
    stampFile.set(layout.buildDirectory.file("cosmocc/$cosmoccVersion.stamp"))
}

val devtoolsRevisionFile = layout.buildDirectory.file("generated/devtools-revision.txt")
val writeRevision = tasks.register<GitRevision>("writeRevision") {
    gitDirectory.set(repository)
    revisionFile.set(devtoolsRevisionFile)
}

val pnpmInstall = tasks.register<PnpmExec>("pnpmInstall") {
    group = "build"
    description = "Install the pinned TypeScript toolchain and runtime dependencies."
    pnpm.set(pnpmPackage)
    workingDir = layout.projectDirectory.asFile
    args("install", "--frozen-lockfile")
    inputs.files("package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml")
        .withPathSensitivity(PathSensitivity.RELATIVE)
    outputs.file("node_modules/.modules.yaml")
}

val generatedProtoDir = layout.buildDirectory.dir("generated/proto")
val generateProto = tasks.register<NodeExec>("generateProto") {
    group = "build"
    description = "Generate TypeScript protobuf classes with buf and protoc-gen-ts."
    dependsOn(pnpmInstall)
    inputs.dir(repository.dir("proto/src/main/proto"))
        .withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.file(repository.file("proto/buf.yaml"))
        .withPathSensitivity(PathSensitivity.NONE)
    inputs.file(
        repository.file(
            "3rdparty/gvisor/sandboxexec/proto/sandbox_options_go_proto/sandbox_options.pb.go",
        ),
    ).withPathSensitivity(PathSensitivity.NONE)
    inputs.files("buf.gen.yaml", "scripts/gen-proto.mjs")
        .withPathSensitivity(PathSensitivity.RELATIVE)
    outputs.dir(generatedProtoDir)
    workingDir = layout.projectDirectory.asFile
    args("scripts/gen-proto.mjs")
}

fun registerBundle(taskName: String, name: String, entry: String) =
    tasks.register<NodeExec>(taskName) {
        group = "build"
        description = "Bundle $entry into a single ESM file for qjsc."
        dependsOn(pnpmInstall, generateProto, writeRevision)
        val output = layout.buildDirectory.file("ts/$name.js")
        inputs.files(fileTree(".") { include("ts/**/*.ts", "tests/**/*.ts") })
            .withPathSensitivity(PathSensitivity.RELATIVE)
        inputs.file("scripts/build.mjs").withPathSensitivity(PathSensitivity.NONE)
        inputs.dir(generatedProtoDir).withPathSensitivity(PathSensitivity.RELATIVE)
        inputs.file(devtoolsRevisionFile).withPathSensitivity(PathSensitivity.NONE)
        outputs.file(output)
        workingDir = layout.projectDirectory.asFile
        doFirst {
            setArgs(
                listOf(
                    "scripts/build.mjs",
                    "--entry",
                    entry,
                    "--out",
                    output.get().asFile.absolutePath,
                    "--revision-file",
                    devtoolsRevisionFile.get().asFile.absolutePath,
                ),
            )
        }
    }

val bundleMain = registerBundle("bundleMain", "main", "ts/main.ts")
val bundleTests = registerBundle("bundleTests", "tests", "tests/run.ts")

val quickjsDir = repository.dir("3rdparty/quickjs-ng")
val quickjsSources = fileTree(quickjsDir) {
    include("CMakeLists.txt", "*.c", "*.h", "gen/*.c")
}

val buildHostQjsc = tasks.register<CMakeBuild>("buildHostQjsc") {
    group = "build"
    description = "Build the host qjsc bytecode compiler from 3rdparty/quickjs-ng."
    sourceDirectory.set(quickjsDir)
    buildDirectory.set(layout.buildDirectory.dir("cmake/host-quickjs"))
    definitions.put("CMAKE_BUILD_TYPE", "Release")
    definitions.put("QJS_BUILD_LIBC", "ON")
    definitions.put("QJS_ENABLE_INSTALL", "OFF")
    targets.add("qjsc")
    inputs.files(quickjsSources).withPathSensitivity(PathSensitivity.RELATIVE)
    outputs.file(layout.buildDirectory.file("cmake/host-quickjs/$qjscExe"))
}

fun registerBytecode(taskName: String, name: String, bundle: TaskProvider<NodeExec>) =
    tasks.register<Exec>(taskName) {
        group = "build"
        description = "Compile the $name bundle into a QuickJS bytecode C array."
        dependsOn(bundle, buildHostQjsc)
        val qjsc = layout.buildDirectory.file("cmake/host-quickjs/$qjscExe")
        val input = bundle.map { it.outputs.files.singleFile }
        val output = layout.buildDirectory.file("generated/bytecode/$name.c")
        inputs.file(input).withPathSensitivity(PathSensitivity.NONE)
        inputs.file(qjsc).withPathSensitivity(PathSensitivity.NONE)
        outputs.file(output)
        doFirst {
            output.get().asFile.parentFile.mkdirs()
            commandLine(
                qjsc.get().asFile.absolutePath,
                "-m",
                "-s",
                "-M",
                "devtools:sys",
                "-M",
                "devtools:h2",
                "-M",
                "devtools:npipe",
                "-N",
                if (name == "main") "devtools_bundle" else "devtools_test_bundle",
                "-o",
                output.get().asFile.absolutePath,
                input.get().absolutePath,
            )
        }
    }

val compileBytecode = registerBytecode("bytecodeMain", "main", bundleMain)
val compileTestBytecode = registerBytecode("bytecodeTests", "tests", bundleTests)

val devtoolsNativeSources = fileTree(layout.projectDirectory) {
    include("native/**/*.h", "native/**/*.c", "native/**/*.cpp")
}

fun registerArchBuild(taskName: String, arch: String, triplet: String) =
    tasks.register<CMakeBuild>(taskName) {
        group = "build"
        description = "Build the devtools APE ELF and its host test runner for $arch."
        dependsOn(compileBytecode, compileTestBytecode)
        sourceDirectory.set(layout.projectDirectory)
        buildDirectory.set(layout.buildDirectory.dir("cmake/$arch"))
        toolchainFile.set(repository.file("cmake/vcpkg/toolchains/cosmo-$arch.cmake"))
        vcpkgStamp.from(vcpkgRootStamp)
        vcpkgTriplet.set(triplet)
        vcpkgOverlayTriplets.set(repository.dir("cmake/vcpkg/triplets"))
        cosmoccStamp.set(prepareCosmocc.flatMap { it.stampFile })
        definitions.put("CMAKE_BUILD_TYPE", "MinSizeRel")
        definitions.put("DEVTOOLS_QUICKJS_DIR", quickjsDir.asFile.absolutePath)
        definitions.put(
            "DEVTOOLS_BUNDLE_SOURCE",
            compileBytecode.map { it.outputs.files.singleFile.absolutePath },
        )
        definitions.put(
            "DEVTOOLS_TEST_BUNDLE_SOURCE",
            compileTestBytecode.map { it.outputs.files.singleFile.absolutePath },
        )
        targets.addAll("devtools_bin", "devtools_tests")
        inputs.files(
            // definitions 里只放了字节码文件路径；必须把内容也声明成输入，否则改动 TS
            // 后 CMake 任务仍是 UP-TO-DATE，链接进 APE 的还是旧字节码。
            layout.buildDirectory.file("generated/bytecode/main.c"),
            layout.buildDirectory.file("generated/bytecode/tests.c"),
            devtoolsNativeSources,
            quickjsSources,
            layout.projectDirectory.file("CMakeLists.txt"),
            layout.projectDirectory.file("vcpkg.json"),
            repository.dir("cmake/vcpkg/toolchains").asFileTree,
            repository.dir("cmake/vcpkg/triplets").asFileTree,
        ).withPathSensitivity(PathSensitivity.RELATIVE)
        outputs.files(
            layout.buildDirectory.file("cmake/$arch/devtools.elf"),
            layout.buildDirectory.file("cmake/$arch/devtools_tests.elf"),
        )
    }

val buildX64 = registerArchBuild("buildX64", "x86_64", "x64-cosmo")
val buildArm64 = registerArchBuild("buildArm64", "aarch64", "arm64-cosmo")

val linkApe = tasks.register<ApeLink>("linkApe") {
    group = "build"
    description = "Fuse x86_64 and aarch64 ELFs into the single Fat APE devtools executable."
    dependsOn(buildX64, buildArm64)
    cosmoccStamp.set(prepareCosmocc.flatMap { it.stampFile })
    x64Binary.set(layout.buildDirectory.file("cmake/x86_64/devtools.elf"))
    arm64Binary.set(layout.buildDirectory.file("cmake/aarch64/devtools.elf"))
    outputBinary.set(layout.buildDirectory.file("bin/devtools"))
}

val linkTestApe = tasks.register<ApeLink>("linkTestApe") {
    group = "verification"
    description = "Fuse x86_64 and aarch64 test ELFs into the Fat APE host test runner."
    dependsOn(buildX64, buildArm64)
    cosmoccStamp.set(prepareCosmocc.flatMap { it.stampFile })
    x64Binary.set(layout.buildDirectory.file("cmake/x86_64/devtools_tests.elf"))
    arm64Binary.set(layout.buildDirectory.file("cmake/aarch64/devtools_tests.elf"))
    outputBinary.set(layout.buildDirectory.file("bin/devtools-tests"))
}

val testHost = tasks.register<Exec>("testHost") {
    group = "verification"
    description = "Run the devtools test APE on the host."
    dependsOn(linkTestApe)
    val runner = linkTestApe.flatMap { it.outputBinary }
    inputs.file(runner).withPathSensitivity(PathSensitivity.NONE)
    doFirst {
        val path = runner.get().asFile.absolutePath
        if (isWindows) commandLine(path) else commandLine("/bin/sh", path)
    }
}

val typecheck = tasks.register<NodeExec>("typecheck") {
    group = "verification"
    description = "Type-check the TypeScript layer with the pinned compiler."
    dependsOn(pnpmInstall, generateProto)
    val stamp = layout.buildDirectory.file("typecheck.stamp")
    inputs.files(fileTree(".") { include("ts/**/*.ts", "tests/**/*.ts", "tsconfig.json") })
        .withPathSensitivity(PathSensitivity.RELATIVE)
    inputs.dir(generatedProtoDir).withPathSensitivity(PathSensitivity.RELATIVE)
    outputs.file(stamp)
    workingDir = layout.projectDirectory.asFile
    args("node_modules/typescript/bin/tsc", "--noEmit")
    doLast {
        stamp.get().asFile.apply {
            parentFile.mkdirs()
            writeText("ok\n")
        }
    }
}

val clangFormatCheck = tasks.register<ClangFormat>("clangFormatCheck") {
    group = "verification"
    description = "Verify C/C++ formatting in devtools with the NDK clang-format."
    sources.from(devtoolsNativeSources)
    styleFile.set(repository.file(".clang-format"))
    checkOnly.set(true)
}

val clangFormat = tasks.register<ClangFormat>("clangFormat") {
    group = "formatting"
    description = "Format C/C++ sources in devtools with the NDK clang-format."
    sources.from(devtoolsNativeSources)
    styleFile.set(repository.file(".clang-format"))
    checkOnly.set(false)
}

// 宿主 CLI 是 devtools 自己的资产：APK 内的 assets/host/devtools 由本模块交付。
val stageHostAssets = tasks.register<GeneratedDirectory>("stageHostAssets") {
    group = "build"
    description = "Stage the Fat APE as the APK asset host/devtools."
    outputDirectory.set(layout.buildDirectory.dir("generated/hostAssets"))
    from(linkApe.flatMap { it.outputBinary }) {
        into("host")
        rename { "devtools" }
    }
}

androidComponents.onVariants { variant ->
    variant.sources.assets?.addGeneratedSourceDirectory(
        stageHostAssets,
        GeneratedDirectory::outputDirectory,
    )
}

tasks.named("assemble") { dependsOn(linkApe) }
tasks.named("check") { dependsOn(clangFormatCheck, testHost, typecheck) }
