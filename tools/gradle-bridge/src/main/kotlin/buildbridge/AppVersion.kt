package buildbridge

import java.io.File

/** Parses app versionCode and versionName from the single Starlark source of truth. */
internal data class AppVersion(val versionCode: Int, val versionName: String) {
    companion object {
        fun load(file: File): AppVersion {
            require(file.isFile) { "App version file not found: ${file.absolutePath}" }
            val text = file.readText(Charsets.UTF_8)
            val versionCode = AndroidVersions.readInt(text, "APP_VERSION_CODE", file)
            val versionName = AndroidVersions.readString(text, "APP_VERSION_NAME", file)
            require(versionCode > 0) {
                "APP_VERSION_CODE must be positive (got $versionCode) in ${file.absolutePath}"
            }
            require(versionName.isNotBlank()) {
                "APP_VERSION_NAME must not be blank in ${file.absolutePath}"
            }
            return AppVersion(versionCode = versionCode, versionName = versionName)
        }
    }
}
