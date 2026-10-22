plugins {
    base
}

val cargoTest = tasks.register<Exec>("cargoTest") {
    group = "verification"
    description = "Test the new shim compiler on the host."
    commandLine("cargo", "test", "--locked", "--manifest-path", "Cargo.toml")
}

val checkHostedAbi = tasks.register<Exec>("checkHostedAbi") {
    group = "verification"
    description = "Compare the generated hosted ABI with the current Go declarations."
    commandLine("python3", "tools/abi/generate.py", "--check")
    mustRunAfter(":core:generateGoProto")
}

tasks.named("check") { dependsOn(cargoTest, checkHostedAbi) }
