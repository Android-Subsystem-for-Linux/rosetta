package buildtools.hilt

import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class FeatureBridgeScannerTest {
    @Test
    fun readsAggregatedDepsDirectlyViaAsmAndTreatsEmptyTestAsProd() {
        val workDir = Files.createTempDirectory("hilt-asm-scanner-test-")
        try {
            val jar1 = workDir.resolve("split.jar")
            val jar2 = workDir.resolve("dup.jar")
            val prodDep = FeatureBridgeTestFixtures.aggregatedDep(
                internalName = "hilt_aggregated_deps/_test_SampleModule",
                components = listOf("dagger.hilt.components.SingletonComponent"),
                module = "test.SampleModule",
                test = "",
            )
            val testDep = FeatureBridgeTestFixtures.aggregatedDep(
                internalName = "hilt_aggregated_deps/_test_TestOnlyModule",
                components = listOf("dagger.hilt.components.SingletonComponent"),
                module = "test.TestOnlyModule",
                test = "test.MyHiltTest",
            )
            FeatureBridgeTestFixtures.writeJar(
                jar1,
                mapOf(
                    "com/example/my_hilt_aggregated_deps/Ignored.class" to
                        FeatureBridgeTestFixtures.emptyClass(
                            "com/example/my_hilt_aggregated_deps/Ignored",
                        ),
                    "hilt_aggregated_deps/_test_SampleModule.class" to prodDep,
                    "hilt_aggregated_deps/_test_TestOnlyModule.class" to testDep,
                ),
            )
            FeatureBridgeTestFixtures.writeJar(
                jar2,
                mapOf("hilt_aggregated_deps/_test_SampleModule.class" to prodDep),
            )

            val records = FeatureBridgeScanner.readAggregatedDeps(
                listOf(jar1.toFile(), jar2.toFile()),
            )
            assertEquals(2, records.size)
            val prod = records.single { it.modules == listOf("test.SampleModule") }
            assertNull(prod.test)
            val testRec = records.single { it.modules == listOf("test.TestOnlyModule") }
            assertEquals("test.MyHiltTest", testRec.test)
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    @Test
    fun rejectsBaseFeatureAggregatedDepCollision() {
        val workDir = Files.createTempDirectory("hilt-scanner-collision-test-")
        try {
            val baseJar = workDir.resolve("base.jar")
            val splitJar = workDir.resolve("split.jar")
            val dupStub = FeatureBridgeTestFixtures.aggregatedDep(
                internalName = "hilt_aggregated_deps/_test_SharedModule",
                components = listOf("dagger.hilt.components.SingletonComponent"),
                module = "test.SharedModule",
            )
            FeatureBridgeTestFixtures.writeJar(
                baseJar,
                mapOf("hilt_aggregated_deps/_test_SharedModule.class" to dupStub),
            )
            FeatureBridgeTestFixtures.writeJar(
                splitJar,
                mapOf("hilt_aggregated_deps/_test_SharedModule.class" to dupStub),
            )

            ClasspathIndex(listOf(splitJar.toFile(), baseJar.toFile())).use { cp ->
                try {
                    FeatureBridgeScanner.scan(
                        inputJars = listOf(splitJar.toFile()),
                        baseJars = listOf(baseJar.toFile()),
                        classpath = cp,
                        baseEntryPointFqcns = emptyList(),
                        bridgeAnnotationFqcns = emptyList(),
                        packageName = "test.gen",
                        bridgeName = "Dup",
                        contributorInterfaceFqcn = "test.Spi",
                        contextClassFqcn = "test.Ctx",
                        viewModelContextClassFqcn = "test.VmCtx",
                    )
                    fail("Expected collision error")
                } catch (expected: IllegalStateException) {
                    assertTrue(expected.message.orEmpty().contains("_test_SharedModule"))
                }
            }
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    @Test
    fun rejectsViewModelComponentAndMembersInjectorBaseBridges() {
        val workDir = Files.createTempDirectory("hilt-scanner-invalid-bridge-test-")
        try {
            val badBridgeJar = workDir.resolve("bad_bridges.jar")
            val emptySplitJar = workDir.resolve("empty_split.jar")
            FeatureBridgeTestFixtures.writeJar(emptySplitJar, emptyMap())
            FeatureBridgeTestFixtures.writeJar(
                badBridgeJar,
                mapOf(
                    "test/base/VmBridge.class" to FeatureBridgeTestFixtures.singleMethodEntryPoint(
                        internalName = "test/base/VmBridge",
                        componentInternal = "dagger/hilt/android/components/ViewModelComponent",
                        methodName = "tag",
                        methodDesc = "()Ljava/lang/String;",
                    ),
                    "test/base/MembersBridge.class" to
                        FeatureBridgeTestFixtures.singleMethodEntryPoint(
                            internalName = "test/base/MembersBridge",
                            componentInternal = "dagger/hilt/android/components/ActivityComponent",
                            methodName = "injector",
                            methodDesc = "()Ldagger/MembersInjector;",
                            methodSig = "()Ldagger/MembersInjector<Ljava/lang/String;>;",
                        ),
                    "test/base/NestedProviderBridge.class" to
                        FeatureBridgeTestFixtures.singleMethodEntryPoint(
                            internalName = "test/base/NestedProviderBridge",
                            componentInternal = "dagger/hilt/android/components/ActivityComponent",
                            methodName = "nested",
                            methodDesc = "()Ljavax/inject/Provider;",
                            methodSig = "()Ljavax/inject/Provider<" +
                                "Ldagger/Lazy<Ljava/lang/String;>;>;",
                        ),
                    "test/base/UnboundGenericBridge.class" to
                        FeatureBridgeTestFixtures.singleMethodEntryPoint(
                            internalName = "test/base/UnboundGenericBridge",
                            componentInternal = "dagger/hilt/android/components/ActivityComponent",
                            methodName = "unbound",
                            methodDesc = "()Ljava/lang/Object;",
                            methodSig = "()TT;",
                        ),
                ),
            )

            ClasspathIndex(listOf(emptySplitJar.toFile(), badBridgeJar.toFile())).use { cp ->
                assertInvalidBaseBridge(
                    emptySplitJar,
                    cp,
                    "test.base.VmBridge",
                    "ViewModelComponent",
                )
                assertInvalidBaseBridge(
                    emptySplitJar,
                    cp,
                    "test.base.MembersBridge",
                    "MembersInjector",
                )
                assertInvalidBaseBridge(
                    emptySplitJar,
                    cp,
                    "test.base.NestedProviderBridge",
                    "cannot nest Dagger framework",
                )
                assertInvalidBaseBridge(
                    emptySplitJar,
                    cp,
                    "test.base.UnboundGenericBridge",
                    "Unbound type variable",
                )
            }
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    private fun assertInvalidBaseBridge(
        splitJar: java.nio.file.Path,
        cp: ClasspathIndex,
        bridgeFqcn: String,
        expectedToken: String,
    ) {
        try {
            FeatureBridgeScanner.scan(
                inputJars = listOf(splitJar.toFile()),
                baseJars = emptyList(),
                classpath = cp,
                baseEntryPointFqcns = listOf(bridgeFqcn),
                bridgeAnnotationFqcns = emptyList(),
                packageName = "test.gen",
                bridgeName = "Invalid",
                contributorInterfaceFqcn = "test.Spi",
                contextClassFqcn = "test.Ctx",
                viewModelContextClassFqcn = "test.VmCtx",
            )
            fail("Expected IllegalArgumentException containing '$expectedToken'")
        } catch (expected: IllegalArgumentException) {
            assertTrue(expected.message.orEmpty().contains(expectedToken))
        }
    }
}
