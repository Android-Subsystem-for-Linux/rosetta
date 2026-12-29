package buildbridge

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

/** Unit tests for [BazelIdeSync] path mapping, module aggregation, and Gradle 9 directory checks. */
class BazelIdeSyncTest {
    @get:Rule
    val tempFolder: TemporaryFolder = TemporaryFolder()

    @Test
    fun toGradlePathStripsKotlinSegment() {
        assertEquals(":app:base", BazelIdeSync.toGradlePath("app/base"))
        assertEquals(":runtime:sentry", BazelIdeSync.toGradlePath("runtime/sentry/kotlin"))
        assertEquals(
            ":runtime:graphics:turnip",
            BazelIdeSync.toGradlePath("runtime/graphics/kotlin/turnip"),
        )
        assertEquals(
            ":runtime:inference:api",
            BazelIdeSync.toGradlePath("runtime/inference/kotlin/api"),
        )
        assertEquals(":tools:gradle-bridge", BazelIdeSync.toGradlePath("tools/gradle-bridge"))
    }

    @Test
    fun aggregateModulesRejectsDuplicateGradlePaths() {
        val targets = listOf(
            BazelIdeSync.TargetInfo(
                label = "//foo/bar:bar",
                pkg = "foo/bar",
                name = "bar",
                kind = "kt_jvm_library",
                srcs = listOf("foo/bar/src/main/kotlin/A.kt"),
            ),
            BazelIdeSync.TargetInfo(
                label = "//foo/kotlin/bar:bar",
                pkg = "foo/kotlin/bar",
                name = "bar",
                kind = "kt_jvm_library",
                srcs = listOf("foo/kotlin/bar/src/main/kotlin/B.kt"),
            ),
        )

        val err = assertThrows(IllegalArgumentException::class.java) {
            BazelIdeSync.aggregateModules(targets, appPackage = "app/base")
        }
        assertTrue(err.message.orEmpty().contains("Duplicate Gradle path :foo:bar"))
    }

    @Test
    fun aggregateModulesSelectsNamespaceAndPropagatesAndroid() {
        val targets = listOf(
            BazelIdeSync.TargetInfo(
                label = "//app/base:app_impl",
                pkg = "app/base",
                name = "app_impl",
                kind = "kt_android_library",
                customPackage = "com.example.app.impl",
                isAndroid = true,
                srcs = listOf("app/base/src/main/kotlin/App.kt"),
                directDeps = listOf("//lib/mid:mid"),
            ),
            BazelIdeSync.TargetInfo(
                label = "//app/base:app_res",
                pkg = "app/base",
                name = "app_res",
                kind = "android_library",
                customPackage = "com.example.app",
                isAndroid = true,
            ),
            BazelIdeSync.TargetInfo(
                label = "//lib/android-leaf:leaf",
                pkg = "lib/android-leaf",
                name = "leaf",
                kind = "kt_android_library",
                customPackage = "com.example.leaf.api",
                isAndroid = true,
                srcs = listOf("lib/android-leaf/src/main/kotlin/Leaf.kt"),
            ),
            BazelIdeSync.TargetInfo(
                label = "//lib/mid:mid",
                pkg = "lib/mid",
                name = "mid",
                kind = "kt_jvm_library",
                srcs = listOf("lib/mid/src/main/kotlin/Mid.kt"),
                directDeps = listOf("//lib/android-leaf:leaf"),
            ),
            BazelIdeSync.TargetInfo(
                label = "//tools/pure-jvm:cli",
                pkg = "tools/pure-jvm",
                name = "cli",
                kind = "kt_jvm_library",
                srcs = listOf("tools/pure-jvm/src/main/kotlin/Cli.kt"),
            ),
        )

        val models = BazelIdeSync.aggregateModules(targets, appPackage = "app/base")
            .associateBy { it.pkg }

        val app = requireNotNull(models["app/base"])
        assertTrue(app.isApp)
        assertTrue(app.isAndroid)
        assertEquals("com.example.app", app.namespace)
        assertEquals(listOf(":lib:mid"), app.projectDeps)

        val leaf = requireNotNull(models["lib/android-leaf"])
        assertTrue(leaf.isAndroid)
        assertEquals("com.example.leaf", leaf.namespace)

        val mid = requireNotNull(models["lib/mid"])
        assertTrue(
            "Transitive dependency on Android module must propagate isAndroid",
            mid.isAndroid,
        )
        assertEquals("ide.lib.mid", mid.namespace)
        assertEquals(listOf(":lib:android-leaf"), mid.projectDeps)

        val pureJvm = requireNotNull(models["tools/pure-jvm"])
        assertFalse(pureJvm.isAndroid)
        assertEquals("ide.tools.pure_jvm", pureJvm.namespace)
    }

    @Test
    fun validateParentDirectoriesAcceptsFlatKotlinModulesAndRejectsMissingIntermediate() {
        val ws = tempFolder.root
        File(ws, "runtime/graphics/kotlin/api").mkdirs()
        File(ws, "runtime/graphics/kotlin/turnip").mkdirs()
        File(ws, "runtime/graphics/kotlin/drivers/turnip").mkdirs()

        val validModels = BazelIdeSync.aggregateModules(
            listOf(
                BazelIdeSync.TargetInfo(
                    label = "//runtime/graphics/kotlin/api:api",
                    pkg = "runtime/graphics/kotlin/api",
                    name = "api",
                    kind = "kt_android_library",
                    isAndroid = true,
                    srcs = listOf("runtime/graphics/kotlin/api/src/main/kotlin/Api.kt"),
                ),
                BazelIdeSync.TargetInfo(
                    label = "//runtime/graphics/kotlin/turnip:turnip",
                    pkg = "runtime/graphics/kotlin/turnip",
                    name = "turnip",
                    kind = "kt_android_library",
                    isAndroid = true,
                    srcs = listOf("runtime/graphics/kotlin/turnip/src/main/kotlin/Turnip.kt"),
                ),
            ),
            appPackage = "app/base",
        )
        BazelIdeSync.validateParentDirectories(ws, validModels)

        val brokenModels = BazelIdeSync.aggregateModules(
            listOf(
                BazelIdeSync.TargetInfo(
                    label = "//runtime/graphics/kotlin/drivers/turnip:turnip",
                    pkg = "runtime/graphics/kotlin/drivers/turnip",
                    name = "turnip",
                    kind = "kt_android_library",
                    isAndroid = true,
                    srcs = listOf(
                        "runtime/graphics/kotlin/drivers/turnip/src/main/kotlin/Turnip.kt",
                    ),
                ),
            ),
            appPackage = "app/base",
        )
        val err = assertThrows(IllegalArgumentException::class.java) {
            BazelIdeSync.validateParentDirectories(ws, brokenModels)
        }
        val msg = err.message.orEmpty()
        assertTrue(msg, msg.contains("runtime/graphics/drivers"))
        assertTrue(msg, msg.contains("runtime/graphics/kotlin/drivers/turnip"))
    }
}
