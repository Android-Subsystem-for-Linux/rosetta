package buildbridge

/** Host OS and CPU architecture metadata used for Bazel binary discovery and self-download. */
internal data class HostPlatform(
    val os: Os,
    val arch: String,
    val classifier: String,
    val binaryExtension: String,
    val checksumExtension: String,
    val executableName: String,
    val ndkHostTag: String,
) {
    enum class Os { MACOS, LINUX, WINDOWS }

    val isWindows: Boolean get() = os == Os.WINDOWS

    fun releaseAssetName(version: String): String = if (binaryExtension.isEmpty()) {
        "bazel-$version-$classifier"
    } else {
        "bazel-$version-$classifier.$binaryExtension"
    }

    fun checksumAssetName(version: String): String = "bazel-$version-$classifier.$checksumExtension"

    companion object {
        fun current(
            osName: String = System.getProperty("os.name").orEmpty(),
            osArch: String = System.getProperty("os.arch").orEmpty(),
        ): HostPlatform {
            val lowerOs = osName.lowercase()
            val os = when {
                lowerOs.contains("mac") || lowerOs.contains("darwin") -> Os.MACOS
                lowerOs.contains("win") -> Os.WINDOWS
                lowerOs.contains("linux") -> Os.LINUX
                else -> error("Unsupported host OS for Bazel bridge: $osName")
            }
            val lowerArch = osArch.lowercase()
            val arch = when (lowerArch) {
                "aarch64", "arm64" -> "arm64"
                "x86_64", "amd64" -> "x86_64"
                else -> error("Unsupported host architecture for Bazel bridge: $osArch")
            }
            val osSlug = when (os) {
                Os.MACOS -> "darwin"
                Os.LINUX -> "linux"
                Os.WINDOWS -> "windows"
            }
            val ndkHostTag = when (os) {
                Os.MACOS -> "darwin-x86_64"
                Os.LINUX -> "linux-x86_64"
                Os.WINDOWS -> "windows-x86_64"
            }
            val isWindows = os == Os.WINDOWS
            return HostPlatform(
                os = os,
                arch = arch,
                classifier = "$osSlug-$arch",
                binaryExtension = if (isWindows) "exe" else "",
                checksumExtension = if (isWindows) "exe.sha256" else "sha256",
                executableName = if (isWindows) "bazel.exe" else "bazel",
                ndkHostTag = ndkHostTag,
            )
        }
    }
}
