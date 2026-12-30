package buildtools.lint

import java.nio.file.Files
import java.nio.file.Path
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class QodanaBridgeTest {
    @Test
    fun formatsJarAndJrtUrlsWithForwardSlashesAndMapsBundledPlugins() {
        val iml = QodanaBridgeMain.renderImlXml(
            mod = QodanaBridgeMain.ModuleSpec(
                id = "app_base",
                isTest = false,
                srcs = listOf("app/base/src/main/kotlin/com/example/Main.kt"),
                classpath = listOf("/libs/self.abi.jar", "/libs/dep.jar"),
                friends = listOf("/libs/friend.jar", "/libs/self.abi.jar"),
                selfJars = listOf("/libs/self.abi.jar"),
                plugins = listOf(
                    "kotlin-compose-compiler-plugin-embeddable-2.5.0.jar",
                    "parcelize-compiler.jar",
                ),
                pluginOptions = listOf(
                    "plugin:org.jetbrains.kotlin.parcelize:experimentalCodeGeneration=true",
                ),
            ),
            srcRoots = setOf("app/base/src/main/kotlin"),
            languageVersion = "2.5",
            jvmTarget = "17",
            kotlinLibDir = Path.of("/qodana/plugins/Kotlin/kotlinc/lib"),
            jarToModuleId = mapOf(Path.of("/libs/friend.jar").toAbsolutePath() to "friend_mod"),
        )
        assertTrue(iml.contains("jar:///libs/dep.jar!/"))
        assertTrue(!iml.contains("self.abi.jar"))
        assertTrue(iml.contains("compose-compiler-plugin.jar"))
        assertTrue(iml.contains("parcelize-compiler.jar"))
        assertTrue(iml.contains("-Xfriend-paths=/libs/friend.jar"))
        assertTrue(iml.contains("<friend>friend_mod</friend>"))
        assertTrue(iml.contains("""<orderEntry type="module" module-name="friend_mod" />"""))
        assertEquals(
            "app/base/src/main/kotlin/com/example/Main.kt",
            QodanaBridgeMain.stripModuleStagePrefix(
                "m/app_base__app/app/base/src/main/kotlin/com/example/Main.kt",
            ),
        )
        assertEquals(
            "app/base/src/main/kotlin",
            QodanaBridgeMain.detectSourceRoot("app/base/src/main/kotlin/com/example/Main.kt"),
        )
    }

    @Test
    fun parsesSarifFindingsAndSanityErrors() {
        val sarif = """
            {
              "runs": [{
                "invocations": [{ "exitCode": 255 }],
                "results": [{
                  "ruleId": "KotlinConstantConditions",
                  "message": { "text": "Condition 'x' is always true" },
                  "locations": [{
                    "physicalLocation": {
                      "artifactLocation": { "uri": "a/Foo.kt" },
                      "region": { "startLine": 33 }
                    }
                  }]
                }],
                "properties": {
                  "configProfile": "empty",
                  "qodana.sanity.results": [{
                    "ruleId": "KotlinUnresolvedReference",
                    "message": { "text": "Unresolved reference 'Bar'" },
                    "locations": [{
                      "physicalLocation": {
                        "artifactLocation": { "uri": "a/Foo.kt" },
                        "region": { "startLine": 10 }
                      }
                    }]
                  }]
                }
              }]
            }
        """.trimIndent()
        val summary = QodanaBridgeMain.parseSarif(sarif)
        assertEquals("empty", summary.configProfile)
        assertEquals(
            listOf("a/Foo.kt:33: [KotlinConstantConditions] Condition 'x' is always true"),
            summary.findings,
        )
        assertEquals(
            listOf("a/Foo.kt:10: [KotlinUnresolvedReference] Unresolved reference 'Bar'"),
            summary.sanityErrors,
        )
    }

    @Test
    fun resolveIdeLayoutSupportsPreinstalledRootDirectory() {
        val root = Files.createTempDirectory("qodana-preinstalled-")
        try {
            val kotlinLibDir = Files.createDirectories(root.resolve("plugins/Kotlin/kotlinc/lib"))
            val binDir = Files.createDirectories(root.resolve("bin"))
            val ideaBin = Files.writeString(binDir.resolve("idea"), "#!/bin/sh\n")
            ideaBin.toFile().setExecutable(true)

            val layout = QodanaBridgeMain.resolveIdeLayout(root)
            assertEquals(kotlinLibDir, layout.kotlinLibDir)
            val expectedLauncher = if (System.getProperty("os.name").lowercase().contains("win")) {
                binDir.resolve("idea64.exe")
            } else {
                ideaBin
            }
            assertEquals(expectedLauncher, layout.launcher)
        } finally {
            root.toFile().deleteRecursively()
        }
    }
}
