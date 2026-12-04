package com.github.rosetta.gradle

import org.gradle.api.GradleException

/** Host OS and CPU architecture mapped to official Bazel release naming conventions. */
internal data class HostPlatform(
    val os: Os,
    val arch: String,
    val classifier: String,
    val binaryExtension: String,
    val checksumExtension: String,
    val executableName: String,
) {
    enum class Os { MACOS, LINUX, WINDOWS }

    val isWindows: Boolean get() = os == Os.WINDOWS

    val binaryType: String get() = if (isWindows) "exe" else "bin"

    fun releaseAssetName(version: String): String = if (binaryExtension.isEmpty()) {
        "bazel-$version-$classifier"
    } else {
        "bazel-$version-$classifier.$binaryExtension"
    }

    companion object {
        fun current(
            osName: String = System.getProperty("os.name").orEmpty(),
            osArch: String = System.getProperty("os.arch").orEmpty(),
        ): HostPlatform {
            val osLower = osName.lowercase()
            val os = when {
                osLower.contains("mac") || osLower.contains("darwin") -> Os.MACOS
                osLower.contains("win") -> Os.WINDOWS
                osLower.contains("linux") -> Os.LINUX
                else -> throw GradleException("Unsupported host OS for Bazel toolchain: $osName")
            }
            val arch = when (osArch.lowercase()) {
                "aarch64", "arm64" -> "arm64"

                "x86_64", "amd64" -> "x86_64"

                else -> throw GradleException(
                    "Unsupported host CPU architecture for Bazel toolchain: $osArch",
                )
            }
            val osSlug = when (os) {
                Os.MACOS -> "darwin"
                Os.LINUX -> "linux"
                Os.WINDOWS -> "windows"
            }
            val classifier = "$osSlug-$arch"
            val isWindows = os == Os.WINDOWS
            return HostPlatform(
                os = os,
                arch = arch,
                classifier = classifier,
                binaryExtension = if (isWindows) "exe" else "",
                checksumExtension = if (isWindows) "exe.sha256" else "sha256",
                executableName = if (isWindows) "bazel.exe" else "bazel",
            )
        }
    }
}
