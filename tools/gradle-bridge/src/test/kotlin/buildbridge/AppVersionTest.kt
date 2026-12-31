package buildbridge

import java.io.File
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

/** Unit tests for [AppVersion] Starlark version parsing and validation. */
class AppVersionTest {
    @Test
    fun loadsCalVerPrereleaseWithCommentsAndCrlf() {
        withTempVersionFile(
            "\"\"\"Single source of truth.\"\"\"\r\n\r\n" +
                "APP_VERSION_NAME = \"2027.01.01-alpha.1\"  # prerelease\r\n" +
                "APP_VERSION_CODE = 202701010 # YYYYMMDD + daily rev\r\n",
        ) { file ->
            val version = AppVersion.load(file)
            assertEquals("2027.01.01-alpha.1", version.versionName)
            assertEquals(202701010, version.versionCode)
        }
    }

    @Test
    fun rejectsMissingFile() {
        val dir = Files.createTempDirectory("app-version-missing-")
        try {
            val missing = dir.resolve("version.bzl").toFile()
            assertThrows(IllegalArgumentException::class.java) {
                AppVersion.load(missing)
            }
        } finally {
            dir.toFile().deleteRecursively()
        }
    }

    @Test
    fun rejectsMissingOrBlankVersionName() {
        withTempVersionFile("APP_VERSION_CODE = 202701010\n") { file ->
            assertThrows(IllegalStateException::class.java) {
                AppVersion.load(file)
            }
        }
        withTempVersionFile(
            """
            APP_VERSION_NAME = ""
            APP_VERSION_CODE = 202701010
            """.trimIndent() + "\n",
        ) { file ->
            assertThrows(IllegalStateException::class.java) {
                AppVersion.load(file)
            }
        }
        withTempVersionFile(
            """
            APP_VERSION_NAME = "   "
            APP_VERSION_CODE = 202701010
            """.trimIndent() + "\n",
        ) { file ->
            assertThrows(IllegalArgumentException::class.java) {
                AppVersion.load(file)
            }
        }
    }

    @Test
    fun rejectsMissingNonPositiveMalformedOrOverflowingVersionCode() {
        withTempVersionFile("APP_VERSION_NAME = \"2027.01.01\"\n") { file ->
            assertThrows(IllegalStateException::class.java) {
                AppVersion.load(file)
            }
        }
        withTempVersionFile(
            """
            APP_VERSION_NAME = "2027.01.01"
            APP_VERSION_CODE = 0
            """.trimIndent() + "\n",
        ) { file ->
            assertThrows(IllegalArgumentException::class.java) {
                AppVersion.load(file)
            }
        }
        withTempVersionFile(
            """
            APP_VERSION_NAME = "2027.01.01"
            APP_VERSION_CODE = 202701010abc
            """.trimIndent() + "\n",
        ) { file ->
            assertThrows(IllegalStateException::class.java) {
                AppVersion.load(file)
            }
        }
        withTempVersionFile(
            """
            APP_VERSION_NAME = "2027.01.01"
            APP_VERSION_CODE = 2147483648
            """.trimIndent() + "\n",
        ) { file ->
            assertThrows(IllegalStateException::class.java) {
                AppVersion.load(file)
            }
        }
    }

    private fun withTempVersionFile(content: String, block: (File) -> Unit) {
        val dir = Files.createTempDirectory("app-version-test-")
        try {
            val file = dir.resolve("version.bzl").toFile()
            file.writeText(content, Charsets.UTF_8)
            block(file)
        } finally {
            dir.toFile().deleteRecursively()
        }
    }
}
