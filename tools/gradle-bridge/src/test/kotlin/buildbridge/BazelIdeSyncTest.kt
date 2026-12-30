package buildbridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/** Unit tests for [BazelIdeSync] flat Gradle logical path mapping and module aggregation. */
class BazelIdeSyncTest {
    @Test
    fun toGradlePathKeepsAppNestedAndFlattensLibraries() {
        assertEquals(":app:base", BazelIdeSync.toGradlePath("app/base"))
        assertEquals(":app-webui", BazelIdeSync.toGradlePath("app/webui/kotlin"))
        assertEquals(
            ":framework-foundation-core",
            BazelIdeSync.toGradlePath("framework/foundation/kotlin/core"),
        )
        assertEquals(":runtime-sentry", BazelIdeSync.toGradlePath("runtime/sentry/kotlin"))
        assertEquals(
            ":runtime-graphics-server",
            BazelIdeSync.toGradlePath("runtime/graphics/kotlin/server"),
        )
        assertEquals(
            ":runtime-graphics-drivers-turnip",
            BazelIdeSync.toGradlePath("runtime/graphics/kotlin/drivers/turnip"),
        )
        assertEquals(
            ":runtime-inference-api",
            BazelIdeSync.toGradlePath("runtime/inference/kotlin/api"),
        )
        assertEquals(":tools-gradle-bridge", BazelIdeSync.toGradlePath("tools/gradle-bridge"))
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
        assertTrue(err.message.orEmpty().contains("Duplicate Gradle path :foo-bar"))
    }

    @Test
    fun aggregateModulesRejectsHyphenSlashFlatteningCollision() {
        val targets = listOf(
            BazelIdeSync.TargetInfo(
                label = "//foo/bar-baz:a",
                pkg = "foo/bar-baz",
                name = "a",
                kind = "kt_jvm_library",
                srcs = listOf("foo/bar-baz/src/main/kotlin/A.kt"),
            ),
            BazelIdeSync.TargetInfo(
                label = "//foo/bar/baz:b",
                pkg = "foo/bar/baz",
                name = "b",
                kind = "kt_jvm_library",
                srcs = listOf("foo/bar/baz/src/main/kotlin/B.kt"),
            ),
        )

        val err = assertThrows(IllegalArgumentException::class.java) {
            BazelIdeSync.aggregateModules(targets, appPackage = "app/base")
        }
        assertTrue(err.message.orEmpty().contains("Duplicate Gradle path :foo-bar-baz"))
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
        assertEquals(":app:base", app.gradlePath)
        assertTrue(app.isApp)
        assertTrue(app.isAndroid)
        assertEquals("com.example.app", app.namespace)
        assertEquals(listOf(":lib-mid"), app.projectDeps)

        val leaf = requireNotNull(models["lib/android-leaf"])
        assertEquals(":lib-android-leaf", leaf.gradlePath)
        assertTrue(leaf.isAndroid)
        assertEquals("com.example.leaf", leaf.namespace)

        val mid = requireNotNull(models["lib/mid"])
        assertEquals(":lib-mid", mid.gradlePath)
        assertTrue(
            "Transitive dependency on Android module must propagate isAndroid",
            mid.isAndroid,
        )
        assertEquals("ide.lib.mid", mid.namespace)
        assertEquals(listOf(":lib-android-leaf"), mid.projectDeps)

        val pureJvm = requireNotNull(models["tools/pure-jvm"])
        assertEquals(":tools-pure-jvm", pureJvm.gradlePath)
        assertFalse(pureJvm.isAndroid)
        assertEquals("ide.tools.pure_jvm", pureJvm.namespace)
    }

    @Test
    fun aggregateModulesAllowsDeepKotlinNestingWithoutIntermediateProjects() {
        val models = BazelIdeSync.aggregateModules(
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
                    label = "//runtime/graphics/kotlin/drivers/turnip:turnip",
                    pkg = "runtime/graphics/kotlin/drivers/turnip",
                    name = "turnip",
                    kind = "kt_android_library",
                    isAndroid = true,
                    srcs = listOf(
                        "runtime/graphics/kotlin/drivers/turnip/src/main/kotlin/Turnip.kt",
                    ),
                    directDeps = listOf("//runtime/graphics/kotlin/api:api"),
                ),
            ),
            appPackage = "app/base",
        ).associateBy { it.pkg }

        val turnip = requireNotNull(models["runtime/graphics/kotlin/drivers/turnip"])
        assertEquals(":runtime-graphics-drivers-turnip", turnip.gradlePath)
        assertEquals(listOf(":runtime-graphics-api"), turnip.projectDeps)
    }

    @Test
    fun buildArgsForVariantStampsReleaseBuildsOnly() {
        assertEquals(
            listOf("--stamp", "//app:rosetta_release"),
            IdeSigningHelper.buildArgsForVariant("release", "//app:rosetta_release"),
        )
        assertEquals(
            listOf("--stamp", "//app:rosetta_release_aab"),
            IdeSigningHelper.buildArgsForVariant("release", "//app:rosetta_release_aab"),
        )
        assertEquals(
            listOf("//app:rosetta_debug"),
            IdeSigningHelper.buildArgsForVariant("debug", "//app:rosetta_debug"),
        )
        assertEquals(
            listOf("//app:rosetta_android_test"),
            IdeSigningHelper.buildArgsForVariant("debugAndroidTest", "//app:rosetta_android_test"),
        )
    }
}
