package buildtools.hilt

import java.nio.file.Files
import java.nio.file.Path
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.objectweb.asm.ClassWriter
import org.objectweb.asm.Opcodes
import org.objectweb.asm.Type

class HiltFeatureBridgeGeneratorTest {
    @Test
    fun generatesStatelessBridgeWithAutoDiscoveryGenericsProviderUnwrapAndDualSingleton() {
        val workDir = Files.createTempDirectory("hilt-feature-gen-test-")
        try {
            val baseJar = workDir.resolve("base.jar")
            val splitJar = workDir.resolve("split.jar")
            val outSrcJar = workDir.resolve("out.srcjar")
            val outServiceJar = workDir.resolve("out_services.jar")

            writeFullScenarioBaseJar(baseJar)
            writeFullScenarioSplitJar(splitJar)
            runGenerator(
                splitJar = splitJar,
                baseJar = baseJar,
                outSrcJar = outSrcJar,
                outServiceJar = outServiceJar,
                pkg = "test.split.generated",
                name = "Sample",
            )

            val sources = FeatureBridgeTestFixtures.readTextEntries(outSrcJar)
            val serviceEntries = FeatureBridgeTestFixtures.readTextEntries(outServiceJar)
            assertEquals(
                "test.split.generated.SampleHiltContributor\n",
                serviceEntries["META-INF/services/test.spi.TestContributor"],
            )

            assertSingletonOutputs(sources)
            assertActivityBridgeOutputs(sources)
            assertStatelessContributorOutputs(sources)
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    @Test
    fun prunesActivityAndViewModelTiersWhenBaseHasActivityBridgeAndSplitHasHelperModuleOnly() {
        val workDir = Files.createTempDirectory("hilt-feature-prune-test-")
        try {
            val baseJar = workDir.resolve("base.jar")
            val splitJar = workDir.resolve("split.jar")
            val outSrcJar = workDir.resolve("out.srcjar")

            FeatureBridgeTestFixtures.writeJar(
                baseJar,
                mapOf(
                    "test/base/BaseActivityBridge.class" to
                        FeatureBridgeTestFixtures.singleMethodEntryPoint(
                            internalName = "test/base/BaseActivityBridge",
                            componentInternal = "dagger/hilt/android/components/ActivityComponent",
                            methodName = "tag",
                            methodDesc = "()Ljava/lang/String;",
                            markerAnnotationDesc = "Ltest/spi/BridgeMarker;",
                        ),
                    "hilt_aggregated_deps/_test_base_BaseActivityBridge.class" to
                        FeatureBridgeTestFixtures.aggregatedDep(
                            "hilt_aggregated_deps/_test_base_BaseActivityBridge",
                            components = listOf("dagger.hilt.android.components.ActivityComponent"),
                            entryPoint = "test.base.BaseActivityBridge",
                        ),
                ),
            )
            FeatureBridgeTestFixtures.writeJar(
                splitJar,
                mapOf(
                    "test/split/WorkerService.class" to
                        FeatureBridgeTestFixtures.emptyClass("test/split/WorkerService"),
                    "test/split/WorkerService_GeneratedInjector.class" to
                        FeatureBridgeTestFixtures.injectorInterface(
                            "test/split/WorkerService_GeneratedInjector",
                            "injectWorkerService",
                            "test/split/WorkerService",
                        ),
                    "test/split/VmHelperModule.class" to
                        FeatureBridgeTestFixtures.emptyClass("test/split/VmHelperModule"),
                    "hilt_aggregated_deps/_test_split_WorkerService_GeneratedInjector.class" to
                        FeatureBridgeTestFixtures.aggregatedDep(
                            "hilt_aggregated_deps/_test_split_WorkerService_GeneratedInjector",
                            components = listOf("dagger.hilt.android.components.ServiceComponent"),
                            entryPoint = "test.split.WorkerService_GeneratedInjector",
                        ),
                    "hilt_aggregated_deps/_test_split_VmHelperModule.class" to
                        FeatureBridgeTestFixtures.aggregatedDep(
                            "hilt_aggregated_deps/_test_split_VmHelperModule",
                            components = listOf(
                                "dagger.hilt.android.components.ViewModelComponent",
                            ),
                            module = "test.split.VmHelperModule",
                        ),
                ),
            )

            runGenerator(splitJar, baseJar, outSrcJar, null, "test.split.svc", "SvcOnly")

            val sources = FeatureBridgeTestFixtures.readTextEntries(outSrcJar)
            assertNotNull(sources["test/split/svc/SvcOnlySingletonC.java"])
            assertNotNull(sources["test/split/svc/SvcOnlyServiceC.java"])
            assertNotNull(sources["test/split/svc/SvcOnlyHiltContributor.java"])
            assertFalse("test/split/svc/SvcOnlyActivityRetainedC.java" in sources)
            assertFalse("test/split/svc/SvcOnlyActivityC.java" in sources)
            assertFalse("test/split/svc/SvcOnlyViewModelC.java" in sources)
            assertFalse("test/split/svc/SvcOnlyFragmentC.java" in sources)
            assertFalse("test/split/svc/SvcOnlyViewC.java" in sources)
            assertFalse("test/split/svc/SvcOnlyViewWithFragmentC.java" in sources)

            val contribSrc = requireNotNull(sources["test/split/svc/SvcOnlyHiltContributor.java"])
            assertTrue(contribSrc.contains("createServiceComponent("))
            assertFalse(contribSrc.contains("ownsViewModel("))
            assertFalse(contribSrc.contains("ownsEntryPoint("))
            assertFalse(contribSrc.contains("createActivityComponent("))
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    private fun runGenerator(
        splitJar: Path,
        baseJar: Path,
        outSrcJar: Path,
        outServiceJar: Path?,
        pkg: String,
        name: String,
    ) {
        val args = mutableListOf(
            "--input-jar",
            splitJar.toString(),
            "--base-jar",
            baseJar.toString(),
            "--bridge-annotation",
            "test.spi.BridgeMarker",
            "--package",
            pkg,
            "--name",
            name,
            "--contributor-interface",
            "test.spi.TestContributor",
            "--context-class",
            "test.spi.TestContext",
            "--viewmodel-context-class",
            "test.spi.TestVmContext",
            "--out-srcjar",
            outSrcJar.toString(),
        )
        if (outServiceJar != null) {
            args += listOf("--out-service-jar", outServiceJar.toString())
        }
        HiltFeatureBridgeMain.main(args.toTypedArray())
    }

    private fun assertSingletonOutputs(sources: Map<String, String>) {
        val singletonSrc = requireNotNull(sources["test/split/generated/SampleSingletonC.java"])
        assertTrue(singletonSrc.contains("@Singleton"))
        assertTrue(singletonSrc.contains("@jakarta.inject.Singleton"))
        assertTrue(singletonSrc.contains("GeneratedComponent"))
        assertTrue(singletonSrc.contains("dependencies = {BaseSingletonBridge.class}"))
        assertFalse(singletonSrc.contains("InternalUnmarkedEntryPoint"))
        assertTrue(singletonSrc.contains("SplitModule.class"))
        assertFalse(singletonSrc.contains("OldModule.class"))
        assertFalse(singletonSrc.contains("application(Application"))
        assertFalse("test/split/generated/SampleSingletonC_BuiltinModule.java" in sources)
    }

    private fun assertActivityBridgeOutputs(sources: Map<String, String>) {
        val actBridgeSrc = requireNotNull(
            sources["test/split/generated/SampleActivityC_BaseBridgeModule.java"],
        )
        assertTrue(actBridgeSrc.contains("List<Outer.Inner<Integer>> provide_0_genericItems("))
        assertTrue(actBridgeSrc.contains("String provide_0_label("))
        assertFalse(actBridgeSrc.contains("CharSequence provide_0_label("))
        assertTrue(actBridgeSrc.contains("Outer provide_0_outerProvider("))
        assertTrue(actBridgeSrc.contains("return bridge.outerProvider().get();"))
        assertTrue(actBridgeSrc.contains("Mode provide_0_lazyMode("))
        assertTrue(actBridgeSrc.contains("return bridge.lazyMode().get();"))
        assertTrue(actBridgeSrc.contains("nan = Float.NaN"))
        assertTrue(actBridgeSrc.contains("inf = Double.POSITIVE_INFINITY"))
        assertTrue(actBridgeSrc.contains("ch = '\\u0007'"))

        val actSrc = requireNotNull(sources["test/split/generated/SampleActivityC.java"])
        assertTrue(actSrc.contains("GeneratedComponent"))
        assertTrue(actSrc.contains("SplitActivityEp"))
    }

    private fun assertStatelessContributorOutputs(sources: Map<String, String>) {
        val contribSrc = requireNotNull(
            sources["test/split/generated/SampleHiltContributor.java"],
        )
        assertFalse(contribSrc.contains("ConcurrentHashMap"))
        assertFalse(contribSrc.contains("LifecycleEventObserver"))
        assertFalse(contribSrc.contains("HiltViewModelFactory"))
        assertTrue(contribSrc.contains("targetClass == SplitActivity.class"))
        assertTrue(contribSrc.contains("return ActivityComponent.class;"))
        assertTrue(contribSrc.contains("return modelClass == SplitVm.class;"))
        assertTrue(contribSrc.contains("componentClass == ActivityComponent.class"))
        assertTrue(contribSrc.contains("return entryPoint == SplitActivityEp.class;"))
        assertTrue(contribSrc.contains("createSingletonComponent("))
        assertTrue(contribSrc.contains("createActivityRetainedComponent("))
        assertTrue(contribSrc.contains("createActivityComponent("))
        assertTrue(contribSrc.contains("viewModelKeys("))
        assertTrue(contribSrc.contains("viewModelComponentBuilder("))
    }

    private fun writeFullScenarioBaseJar(baseJar: Path) {
        FeatureBridgeTestFixtures.writeJar(
            baseJar,
            mapOf(
                "test/base/CustomQualifier.class" to FeatureBridgeTestFixtures.qualifierAnnotation(
                    "test/base/CustomQualifier",
                ),
                "test/base/Mode.class" to FeatureBridgeTestFixtures.enumClass("test/base/Mode"),
                "test/base/Outer.class" to FeatureBridgeTestFixtures.emptyClass("test/base/Outer"),
                "test/base/Outer\$Inner.class" to FeatureBridgeTestFixtures.nestedClass(
                    "test/base/Outer",
                    "Inner",
                ),
                "test/base/GenericParentBridge.class" to generateGenericParentBridge(),
                "test/base/BaseSingletonBridge.class" to generateBaseSingletonBridge(),
                "test/base/BaseActivityBridge.class" to generateBaseActivityBridge(),
                "test/base/InternalUnmarkedEntryPoint.class" to
                    FeatureBridgeTestFixtures.singleMethodEntryPoint(
                        internalName = "test/base/InternalUnmarkedEntryPoint",
                        componentInternal = "dagger/hilt/components/SingletonComponent",
                        methodName = "secret",
                        methodDesc = "()Ljava/lang/String;",
                    ),
                "hilt_aggregated_deps/_test_base_BaseSingletonBridge.class" to
                    FeatureBridgeTestFixtures.aggregatedDep(
                        "hilt_aggregated_deps/_test_base_BaseSingletonBridge",
                        components = listOf("dagger.hilt.components.SingletonComponent"),
                        entryPoint = "test.base.BaseSingletonBridge",
                    ),
                "hilt_aggregated_deps/_test_base_BaseActivityBridge.class" to
                    FeatureBridgeTestFixtures.aggregatedDep(
                        "hilt_aggregated_deps/_test_base_BaseActivityBridge",
                        components = listOf("dagger.hilt.android.components.ActivityComponent"),
                        entryPoint = "test.base.BaseActivityBridge",
                    ),
                "hilt_aggregated_deps/_test_base_InternalUnmarkedEntryPoint.class" to
                    FeatureBridgeTestFixtures.aggregatedDep(
                        "hilt_aggregated_deps/_test_base_InternalUnmarkedEntryPoint",
                        components = listOf("dagger.hilt.components.SingletonComponent"),
                        entryPoint = "test.base.InternalUnmarkedEntryPoint",
                    ),
                "dagger/hilt/android/qualifiers/ApplicationContext.class" to
                    FeatureBridgeTestFixtures.qualifierAnnotation(
                        "dagger/hilt/android/qualifiers/ApplicationContext",
                    ),
                "dagger/hilt/android/qualifiers/ActivityContext.class" to
                    FeatureBridgeTestFixtures.qualifierAnnotation(
                        "dagger/hilt/android/qualifiers/ActivityContext",
                    ),
            ),
        )
    }

    private fun writeFullScenarioSplitJar(splitJar: Path) {
        FeatureBridgeTestFixtures.writeJar(
            splitJar,
            mapOf(
                "test/split/SplitModule.class" to
                    FeatureBridgeTestFixtures.emptyClass("test/split/SplitModule"),
                "test/split/OldModule.class" to
                    FeatureBridgeTestFixtures.emptyClass("test/split/OldModule"),
                "test/split/SplitActivity.class" to
                    FeatureBridgeTestFixtures.emptyClass("test/split/SplitActivity"),
                "test/split/SplitActivity_GeneratedInjector.class" to
                    FeatureBridgeTestFixtures.injectorInterface(
                        "test/split/SplitActivity_GeneratedInjector",
                        "injectSplitActivity",
                        "test/split/SplitActivity",
                    ),
                "test/split/SplitActivityEp.class" to
                    FeatureBridgeTestFixtures.emptyClass("test/split/SplitActivityEp"),
                "test/split/SplitVm.class" to
                    FeatureBridgeTestFixtures.emptyClass("test/split/SplitVm"),
                "test/split/SplitVm_HiltModules\$BindsModule.class" to
                    FeatureBridgeTestFixtures.nestedClass(
                        "test/split/SplitVm_HiltModules",
                        "BindsModule",
                    ),
                "test/split/SplitVm_HiltModules\$KeyModule.class" to
                    FeatureBridgeTestFixtures.viewModelKeyModule(
                        "test/split/SplitVm_HiltModules",
                        "test/split/SplitVm",
                    ),
                "hilt_aggregated_deps/_test_split_OldModule.class" to
                    FeatureBridgeTestFixtures.aggregatedDep(
                        "hilt_aggregated_deps/_test_split_OldModule",
                        components = listOf("dagger.hilt.components.SingletonComponent"),
                        module = "test.split.OldModule",
                    ),
                "hilt_aggregated_deps/_test_split_SplitModule.class" to
                    FeatureBridgeTestFixtures.aggregatedDep(
                        "hilt_aggregated_deps/_test_split_SplitModule",
                        components = listOf("dagger.hilt.components.SingletonComponent"),
                        module = "test.split.SplitModule",
                        replaces = listOf("test.split.OldModule"),
                    ),
                "hilt_aggregated_deps/_test_split_SplitActivity_GeneratedInjector.class" to
                    FeatureBridgeTestFixtures.aggregatedDep(
                        "hilt_aggregated_deps/_test_split_SplitActivity_GeneratedInjector",
                        components = listOf("dagger.hilt.android.components.ActivityComponent"),
                        entryPoint = "test.split.SplitActivity_GeneratedInjector",
                    ),
                "hilt_aggregated_deps/_test_split_SplitActivityEp.class" to
                    FeatureBridgeTestFixtures.aggregatedDep(
                        "hilt_aggregated_deps/_test_split_SplitActivityEp",
                        components = listOf("dagger.hilt.android.components.ActivityComponent"),
                        entryPoint = "test.split.SplitActivityEp",
                    ),
                "hilt_aggregated_deps/_test_split_SplitVm_BindsModule.class" to
                    FeatureBridgeTestFixtures.aggregatedDep(
                        "hilt_aggregated_deps/_test_split_SplitVm_BindsModule",
                        components = listOf("dagger.hilt.android.components.ViewModelComponent"),
                        module = "test.split.SplitVm_HiltModules.BindsModule",
                    ),
                "hilt_aggregated_deps/_test_split_SplitVm_KeyModule.class" to
                    FeatureBridgeTestFixtures.aggregatedDep(
                        "hilt_aggregated_deps/_test_split_SplitVm_KeyModule",
                        components = listOf(
                            "dagger.hilt.android.components.ActivityRetainedComponent",
                        ),
                        module = "test.split.SplitVm_HiltModules.KeyModule",
                    ),
            ),
        )
    }

    private fun generateBaseSingletonBridge(): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_INTERFACE or Opcodes.ACC_ABSTRACT,
            "test/base/BaseSingletonBridge",
            null,
            "java/lang/Object",
            null,
        )
        cw.visitAnnotation("Ldagger/hilt/EntryPoint;", false).visitEnd()
        cw.visitAnnotation("Ltest/spi/BridgeMarker;", false).visitEnd()
        cw.visitAnnotation("Ldagger/hilt/InstallIn;", false).apply {
            visitArray("value").apply {
                visit(null, Type.getObjectType("dagger/hilt/components/SingletonComponent"))
                visitEnd()
            }
            visitEnd()
        }
        cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "applicationProvider",
            "()Ljavax/inject/Provider;",
            "()Ljavax/inject/Provider<Landroid/app/Application;>;",
            null,
        ).visitEnd()
        cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "appContext",
            "()Landroid/content/Context;",
            null,
            null,
        ).apply {
            visitAnnotation("Ldagger/hilt/android/qualifiers/ApplicationContext;", false).visitEnd()
            visitEnd()
        }
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun generateGenericParentBridge(): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_INTERFACE or Opcodes.ACC_ABSTRACT,
            "test/base/GenericParentBridge",
            "<T:Ljava/lang/Object;>Ljava/lang/Object;",
            "java/lang/Object",
            null,
        )
        cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "genericItems",
            "()Ljava/util/List;",
            "()Ljava/util/List<TT;>;",
            null,
        ).visitEnd()
        cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "label",
            "()Ljava/lang/CharSequence;",
            null,
            null,
        ).visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun generateBaseActivityBridge(): ByteArray {
        val parentSig = "Ljava/lang/Object;" +
            "Ltest/base/GenericParentBridge<Ltest/base/Outer\$Inner<Ljava/lang/Integer;>;>;"
        val cw = ClassWriter(0)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_INTERFACE or Opcodes.ACC_ABSTRACT,
            "test/base/BaseActivityBridge",
            parentSig,
            "java/lang/Object",
            arrayOf("test/base/GenericParentBridge"),
        )
        cw.visitAnnotation("Ldagger/hilt/EntryPoint;", false).visitEnd()
        cw.visitAnnotation("Ltest/spi/BridgeMarker;", false).visitEnd()
        cw.visitAnnotation("Ldagger/hilt/InstallIn;", false).apply {
            visitArray("value").apply {
                visit(null, Type.getObjectType("dagger/hilt/android/components/ActivityComponent"))
                visitEnd()
            }
            visitEnd()
        }
        cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "activityContext",
            "()Landroid/content/Context;",
            null,
            null,
        ).apply {
            visitAnnotation("Ldagger/hilt/android/qualifiers/ActivityContext;", false).visitEnd()
            visitEnd()
        }
        cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "label",
            "()Ljava/lang/String;",
            null,
            null,
        ).apply {
            visitAnnotation("Ltest/base/CustomQualifier;", true).apply {
                visit("nan", Float.NaN)
                visit("inf", Double.POSITIVE_INFINITY)
                visit("ch", '\u0007')
                visitEnum("mode", "Ltest/base/Mode;", "FAST")
                visitEnd()
            }
            visitEnd()
        }
        cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "outerProvider",
            "()Ljavax/inject/Provider;",
            "()Ljavax/inject/Provider<+Ltest/base/Outer;>;",
            null,
        ).visitEnd()
        cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "lazyMode",
            "()Ldagger/Lazy;",
            "()Ldagger/Lazy<Ltest/base/Mode;>;",
            null,
        ).visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }
}
