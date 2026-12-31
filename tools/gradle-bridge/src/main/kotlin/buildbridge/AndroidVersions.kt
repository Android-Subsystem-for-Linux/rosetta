package buildbridge

import java.io.File

/** Parses Android SDK, NDK, AGP, and Kotlin versions from the single Starlark source of truth. */
internal data class AndroidVersions(
    val compileSdk: Int,
    val compileSdkMinor: Int?,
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
            val compileSdkMajor = readInt(text, "ANDROID_COMPILE_SDK", file)
            val compileSdkFull = readString(text, "ANDROID_COMPILE_SDK_FULL", file)
            val (parsedMajor, parsedMinor) = parseCompileSdkFull(compileSdkFull, file)
            require(parsedMajor == compileSdkMajor) {
                "ANDROID_COMPILE_SDK ($compileSdkMajor) mismatches ANDROID_COMPILE_SDK_FULL " +
                    "($compileSdkFull) in ${file.absolutePath}"
            }
            return AndroidVersions(
                compileSdk = compileSdkMajor,
                compileSdkMinor = parsedMinor,
                targetSdk = readInt(text, "ANDROID_TARGET_SDK", file),
                minSdk = readInt(text, "ANDROID_MIN_SDK", file),
                ndkVersion = readString(text, "ANDROID_NDK_VERSION", file),
                agpVersion = readString(text, "AGP_VERSION", file),
                kotlinVersion = readString(text, "KOTLIN_VERSION", file),
            )
        }

        private fun parseCompileSdkFull(value: String, file: File): Pair<Int, Int?> {
            val parts = value.split('.')
            val major = parts.firstOrNull()?.toIntOrNull()
                ?: error("Invalid ANDROID_COMPILE_SDK_FULL '$value' in ${file.absolutePath}")
            return when (parts.size) {
                1 -> major to null

                2 -> {
                    val minor = parts[1].toIntOrNull()
                        ?: error(
                            "Invalid minor version in ANDROID_COMPILE_SDK_FULL '$value' " +
                                "in ${file.absolutePath}",
                        )
                    major to minor.takeIf { it > 0 }
                }

                else -> error("Invalid ANDROID_COMPILE_SDK_FULL '$value' in ${file.absolutePath}")
            }
        }

        internal fun readString(text: String, key: String, file: File): String =
            Regex("""^$key\s*=\s*"([^"]+)"(?:\s*(?:#.*)?)?\r?$""", RegexOption.MULTILINE)
                .find(text)
                ?.groupValues
                ?.get(1)
                ?: error("Missing $key in ${file.absolutePath}")

        internal fun readInt(text: String, key: String, file: File): Int {
            val raw = Regex("""^$key\s*=\s*(\d+)(?:\s*(?:#.*)?)?\r?$""", RegexOption.MULTILINE)
                .find(text)
                ?.groupValues
                ?.get(1)
                ?: error("Missing integer $key in ${file.absolutePath}")
            return raw.toIntOrNull()
                ?: error("Invalid 32-bit integer $key ($raw) in ${file.absolutePath}")
        }
    }
}
