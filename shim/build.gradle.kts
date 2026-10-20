plugins {
    base
}

val cargoTest = tasks.register<Exec>("cargoTest") {
    group = "verification"
    description = "Test the new shim compiler on the host."
    commandLine("cargo", "test", "--locked", "--manifest-path", "Cargo.toml")
}

tasks.named("check") { dependsOn(cargoTest) }
