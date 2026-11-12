plugins {
    base
}

val xta64Build = tasks.register<Exec>("xta64Build") {
    group = "verification"
    description = "Build the xta64 loader for the guest."
    workingDir = projectDir
    commandLine(
        "cargo",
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
