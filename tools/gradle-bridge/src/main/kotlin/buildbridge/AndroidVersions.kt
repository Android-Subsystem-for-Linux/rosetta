package buildbridge

import java.io.File

/** Parses Android SDK, NDK, AGP, and Kotlin versions from the single Starlark source of truth. */
internal data class AndroidVersions(
    val compileSdk: Int,
    val compileSdkMinor: Int,
    val targetSdk: Int,
    val minSdk: Int,
    val ndkVersion: String,
    val agpVersion: String,
    val kotlinVersion: String,
) {
    companion object {
        fun load(file: File): AndroidVersions {
            require(file.isFile) { "Versions file not found: ${file.absolutePath}" }
            val text = file.readText(Charsets.UTF_8)
            return AndroidVersions(
                compileSdk = readInt(text, "ANDROID_COMPILE_SDK", file),
                compileSdkMinor = readInt(text, "ANDROID_COMPILE_SDK_MINOR", file),
                targetSdk = readInt(text, "ANDROID_TARGET_SDK", file),
                minSdk = readInt(text, "ANDROID_MIN_SDK", file),
                ndkVersion = readString(text, "ANDROID_NDK_VERSION", file),
                agpVersion = readString(text, "AGP_VERSION", file),
                kotlinVersion = readString(text, "KOTLIN_VERSION", file),
            )
        }

        private fun readString(text: String, key: String, file: File): String =
            Regex("""^$key\s*=\s*"([^"]+)"""", RegexOption.MULTILINE)
                .find(text)
                ?.groupValues
                ?.get(1)
                ?: error("Missing $key in ${file.absolutePath}")

        private fun readInt(text: String, key: String, file: File): Int =
            Regex("""^$key\s*=\s*(\d+)""", RegexOption.MULTILINE)
                .find(text)
                ?.groupValues
                ?.get(1)
                ?.toInt()
                ?: error("Missing integer $key in ${file.absolutePath}")
    }
}
