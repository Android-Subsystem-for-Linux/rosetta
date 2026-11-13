plugins {
    base
}

// cargo 由根项目解析；构建脚本还会调用 cmake 与 zig，所以把工具目录一并放进 PATH。
val cargoBin = rootProject.extra["cargoBin"] as String
val toolPath = rootProject.extra["toolPath"] as String

val xta64Build = tasks.register<Exec>("xta64Build") {
    group = "verification"
    description = "Build the xta64 loader for the guest."
    workingDir = projectDir
    environment("PATH", toolPath)
    commandLine(
        cargoBin,
        "run",
        "--quiet",
        "--locked",
        "--manifest-path",
        "tools/xta64-build/Cargo.toml",
        "--",
        "loader",
        layout.buildDirectory.dir("guest").get().asFile.absolutePath,
    )
}

tasks.named("check") { dependsOn(xta64Build) }
