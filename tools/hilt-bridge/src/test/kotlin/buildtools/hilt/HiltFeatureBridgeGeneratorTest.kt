package buildtools.hilt

import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.jar.JarEntry
import java.util.jar.JarFile
import java.util.jar.JarOutputStream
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
    fun generatesFullComponentTreeWithGenericQualifiersAndBuiltinDedup() {
        val workDir = Files.createTempDirectory("hilt-feature-gen-test-")
        try {
            val baseJar = workDir.resolve("base.jar")
            val splitJar = workDir.resolve("split.jar")
            val outSrcJar = workDir.resolve("out.srcjar")
            val outServiceJar = workDir.resolve("out_services.jar")

            writeJar(
                baseJar,
                mapOf(
                    "test/base/CustomQualifier.class" to generateQualifierAnnotation(
                        "test/base/CustomQualifier",
                    ),
                    "test/base/Mode.class" to generateEnum("test/base/Mode"),
                    "test/base/Outer.class" to generateEmptyClass("test/base/Outer"),
                    "test/base/Outer\$Inner.class" to generateNestedClass(
                        "test/base/Outer",
                        "Inner",
                    ),
                    "test/base/BaseSingletonBridge.class" to generateBaseSingletonBridge(),
                    "test/base/BaseActivityBridge.class" to generateBaseActivityBridge(),
                    "dagger/hilt/android/qualifiers/ApplicationContext.class" to
                        generateQualifierAnnotation(
                            "dagger/hilt/android/qualifiers/ApplicationContext",
                        ),
                    "dagger/hilt/android/qualifiers/ActivityContext.class" to
                        generateQualifierAnnotation(
                            "dagger/hilt/android/qualifiers/ActivityContext",
                        ),
                ),
            )

            writeJar(
                splitJar,
                mapOf(
                    "test/split/SplitModule.class" to generateEmptyClass("test/split/SplitModule"),
                    "test/split/OldModule.class" to generateEmptyClass("test/split/OldModule"),
                    "test/split/BaseSplitActivity.class" to
                        generateEmptyClass("test/split/BaseSplitActivity"),
                    "test/split/ChildSplitActivity.class" to generateSubclass(
                        "test/split/ChildSplitActivity",
                        "test/split/BaseSplitActivity",
                    ),
                    "test/split/BaseSplitActivity_GeneratedInjector.class" to
                        generateInjectorInterface(
                            "test/split/BaseSplitActivity_GeneratedInjector",
                            "injectBaseSplitActivity",
                            "test/split/BaseSplitActivity",
                        ),
                    "test/split/ChildSplitActivity_GeneratedInjector.class" to
                        generateInjectorInterface(
                            "test/split/ChildSplitActivity_GeneratedInjector",
                            "injectChildSplitActivity",
                            "test/split/ChildSplitActivity",
                        ),
                    "test/split/SplitVm_HiltModules\$BindsModule.class" to
                        generateNestedClass("test/split/SplitVm_HiltModules", "BindsModule"),
                    "test/split/SplitVm_HiltModules\$KeyModule.class" to
                        generateNestedClass("test/split/SplitVm_HiltModules", "KeyModule"),
                    "hilt_aggregated_deps/_test_split_OldModule.class" to
                        generateAggregatedDep(
                            "hilt_aggregated_deps/_test_split_OldModule",
                            components = listOf("dagger.hilt.components.SingletonComponent"),
                            module = "test.split.OldModule",
                        ),
                    "hilt_aggregated_deps/_test_split_SplitModule.class" to
                        generateAggregatedDep(
                            "hilt_aggregated_deps/_test_split_SplitModule",
                            components = listOf("dagger.hilt.components.SingletonComponent"),
                            module = "test.split.SplitModule",
                            replaces = listOf("test.split.OldModule"),
                        ),
                    "hilt_aggregated_deps/_test_split_BaseSplitActivity_GeneratedInjector.class" to
                        generateAggregatedDep(
                            "hilt_aggregated_deps/_test_split_BaseSplitActivity_GeneratedInjector",
                            components = listOf("dagger.hilt.android.components.ActivityComponent"),
                            entryPoint = "test.split.BaseSplitActivity_GeneratedInjector",
                        ),
                    "hilt_aggregated_deps/_test_split_ChildSplitActivity_GeneratedInjector.class" to
                        generateAggregatedDep(
                            "hilt_aggregated_deps/_test_split_ChildSplitActivity_GeneratedInjector",
                            components = listOf("dagger.hilt.android.components.ActivityComponent"),
                            entryPoint = "test.split.ChildSplitActivity_GeneratedInjector",
                        ),
                    "hilt_aggregated_deps/_test_split_SplitVm_BindsModule.class" to
                        generateAggregatedDep(
                            "hilt_aggregated_deps/_test_split_SplitVm_BindsModule",
                            components = listOf(
                                "dagger.hilt.android.components.ViewModelComponent",
                            ),
                            module = "test.split.SplitVm_HiltModules.BindsModule",
                        ),
                    "hilt_aggregated_deps/_test_split_SplitVm_KeyModule.class" to
                        generateAggregatedDep(
                            "hilt_aggregated_deps/_test_split_SplitVm_KeyModule",
                            components = listOf(
                                "dagger.hilt.android.components.ActivityRetainedComponent",
                            ),
                            module = "test.split.SplitVm_HiltModules.KeyModule",
                        ),
                ),
            )

            HiltFeatureBridgeMain.main(
                arrayOf(
                    "--input-jar",
                    splitJar.toString(),
                    "--classpath-jar",
                    baseJar.toString(),
                    "--base-entry-point",
                    "test.base.BaseSingletonBridge",
                    "--base-entry-point",
                    "test.base.BaseActivityBridge",
                    "--package",
                    "test.split.generated",
                    "--name",
                    "Sample",
                    "--contributor-interface",
                    "test.spi.TestContributor",
                    "--context-class",
                    "test.spi.TestContext",
                    "--viewmodel-context-class",
                    "test.spi.TestVmContext",
                    "--out-srcjar",
                    outSrcJar.toString(),
                    "--out-service-jar",
                    outServiceJar.toString(),
                ),
            )

            val sources = readTextEntries(outSrcJar)
            val serviceEntries = readTextEntries(outServiceJar)

            assertEquals(
                "test.split.generated.SampleHiltContributor\n",
                serviceEntries["META-INF/services/test.spi.TestContributor"],
            )

            // Root SingletonC has BaseSingletonBridge dependency, includes SplitModule, excludes
            // replaced OldModule, and omits BuiltinModule because BaseSingletonBridge exposes
            // @ApplicationContext Context and Application.
            val singletonSrc = requireNotNull(sources["test/split/generated/SampleSingletonC.java"])
            assertTrue(singletonSrc.contains("dependencies = {BaseSingletonBridge.class}"))
            assertTrue(singletonSrc.contains("SplitModule.class"))
            assertFalse(singletonSrc.contains("OldModule.class"))
            assertFalse(singletonSrc.contains("application(Application"))
            assertFalse("test/split/generated/SampleSingletonC_BuiltinModule.java" in sources)

            // ActivityC bridge module preserves generic signatures and @CustomQualifier attributes.
            val actBridgeSrc = requireNotNull(
                sources["test/split/generated/SampleActivityC_BaseBridgeModule.java"],
            )
            assertTrue(actBridgeSrc.contains("@DisableInstallInCheck"))
            assertTrue(actBridgeSrc.contains("@CustomQualifier("))
            assertTrue(actBridgeSrc.contains("key = \"alpha\""))
            assertTrue(actBridgeSrc.contains("mode = Mode.FAST"))
            assertTrue(actBridgeSrc.contains("Map<String, List<Outer.Inner<Integer>>>"))
            assertTrue(actBridgeSrc.contains("byte[]"))

            // ActivityC builtin module skips @ActivityContext Context (already exposed by
            // BaseActivityBridge) while keeping FragmentActivity.
            val actBuiltinSrc = requireNotNull(
                sources["test/split/generated/SampleActivityC_BuiltinModule.java"],
            )
            assertFalse(actBuiltinSrc.contains("provideActivityContext"))
            assertTrue(actBuiltinSrc.contains("provideFragmentActivity"))

            // Unused tiers (Service, Fragment, View, ViewWithFragment) are pruned.
            assertFalse("test/split/generated/SampleServiceC.java" in sources)
            assertFalse("test/split/generated/SampleFragmentC.java" in sources)
            assertFalse("test/split/generated/SampleViewC.java" in sources)
            assertFalse("test/split/generated/SampleViewWithFragmentC.java" in sources)

            // ViewModelC and ActivityRetainedC reuse standard Hilt interfaces and wrapper modules.
            val retainedSrc = requireNotNull(
                sources["test/split/generated/SampleActivityRetainedC.java"],
            )
            assertTrue(
                retainedSrc.contains(
                    "HiltWrapper_DefaultViewModelFactories_RetainedActivityModule",
                ),
            )
            val vmSrc = requireNotNull(sources["test/split/generated/SampleViewModelC.java"])
            assertTrue(vmSrc.contains("HiltWrapper_HiltViewModelFactory_ViewModelModule"))
            assertTrue(vmSrc.contains("ViewModelFactoriesEntryPoint"))
            assertTrue(vmSrc.contains("ViewModelComponentBuilder"))

            // Contributor checks ChildSplitActivity BEFORE BaseSplitActivity (subclass first!)
            // and delegates ViewModel creation to HiltViewModelFactory.
            val contribSrc = requireNotNull(
                sources["test/split/generated/SampleHiltContributor.java"],
            )
            val childIdx = contribSrc.indexOf("target instanceof ChildSplitActivity")
            val baseIdx = contribSrc.indexOf("target instanceof BaseSplitActivity")
            assertTrue(
                "ChildSplitActivity must precede BaseSplitActivity",
                childIdx in 0 until baseIdx,
            )
            assertTrue(contribSrc.contains("addOnClearedListener"))
            assertTrue(contribSrc.contains("Lifecycle.Event.ON_DESTROY"))
            assertTrue(contribSrc.contains("new HiltViewModelFactory("))
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    @Test
    fun prunesActivityTiersWhenSplitContainsOnlyService() {
        val workDir = Files.createTempDirectory("hilt-feature-prune-test-")
        try {
            val splitJar = workDir.resolve("split.jar")
            val outSrcJar = workDir.resolve("out.srcjar")

            writeJar(
                splitJar,
                mapOf(
                    "test/split/WorkerService.class" to
                        generateEmptyClass("test/split/WorkerService"),
                    "test/split/WorkerService_GeneratedInjector.class" to
                        generateInjectorInterface(
                            "test/split/WorkerService_GeneratedInjector",
                            "injectWorkerService",
                            "test/split/WorkerService",
                        ),
                    "hilt_aggregated_deps/_test_split_WorkerService_GeneratedInjector.class" to
                        generateAggregatedDep(
                            "hilt_aggregated_deps/_test_split_WorkerService_GeneratedInjector",
                            components = listOf("dagger.hilt.android.components.ServiceComponent"),
                            entryPoint = "test.split.WorkerService_GeneratedInjector",
                        ),
                ),
            )

            HiltFeatureBridgeMain.main(
                arrayOf(
                    "--input-jar",
                    splitJar.toString(),
                    "--package",
                    "test.split.svc",
                    "--name",
                    "SvcOnly",
                    "--contributor-interface",
                    "test.spi.TestContributor",
                    "--context-class",
                    "test.spi.TestContext",
                    "--viewmodel-context-class",
                    "test.spi.TestVmContext",
                    "--out-srcjar",
                    outSrcJar.toString(),
                ),
            )

            val sources = readTextEntries(outSrcJar)
            assertNotNull(sources["test/split/svc/SvcOnlySingletonC.java"])
            assertNotNull(sources["test/split/svc/SvcOnlyServiceC.java"])
            assertNotNull(sources["test/split/svc/SvcOnlyHiltContributor.java"])
            assertFalse("test/split/svc/SvcOnlyActivityRetainedC.java" in sources)
            assertFalse("test/split/svc/SvcOnlyActivityC.java" in sources)
            assertFalse("test/split/svc/SvcOnlyViewModelC.java" in sources)
            assertFalse("test/split/svc/SvcOnlyFragmentC.java" in sources)
            assertFalse("test/split/svc/SvcOnlyViewC.java" in sources)
            assertFalse("test/split/svc/SvcOnlyViewWithFragmentC.java" in sources)

            // Service tier has zero caching and returns null directly for createViewModel.
            val contribSrc = requireNotNull(sources["test/split/svc/SvcOnlyHiltContributor.java"])
            assertFalse(contribSrc.contains("serviceComponents"))
            assertTrue(contribSrc.contains("createViewModel"))
            assertFalse(contribSrc.contains("HiltViewModelFactory"))
        } finally {
            workDir.toFile().deleteRecursively()
        }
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
        val installIn = cw.visitAnnotation("Ldagger/hilt/InstallIn;", false)
        val arr = installIn.visitArray("value")
        arr.visit(null, Type.getObjectType("dagger/hilt/components/SingletonComponent"))
        arr.visitEnd()
        installIn.visitEnd()

        cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "application",
            "()Landroid/app/Application;",
            null,
            null,
        ).visitEnd()

        val ctxMethod = cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "appContext",
            "()Landroid/content/Context;",
            null,
            null,
        )
        ctxMethod.visitAnnotation("Ldagger/hilt/android/qualifiers/ApplicationContext;", false)
            .visitEnd()
        ctxMethod.visitEnd()

        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun generateBaseActivityBridge(): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_INTERFACE or Opcodes.ACC_ABSTRACT,
            "test/base/BaseActivityBridge",
            null,
            "java/lang/Object",
            null,
        )
        cw.visitAnnotation("Ldagger/hilt/EntryPoint;", false).visitEnd()
        val installIn = cw.visitAnnotation("Ldagger/hilt/InstallIn;", false)
        val arr = installIn.visitArray("value")
        arr.visit(null, Type.getObjectType("dagger/hilt/android/components/ActivityComponent"))
        arr.visitEnd()
        installIn.visitEnd()

        val actCtx = cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "activityContext",
            "()Landroid/content/Context;",
            null,
            null,
        )
        actCtx.visitAnnotation("Ldagger/hilt/android/qualifiers/ActivityContext;", false).visitEnd()
        actCtx.visitEnd()

        val qualifiedGeneric = cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "genericTable",
            "()Ljava/util/Map;",
            "()Ljava/util/Map<Ljava/lang/String;Ljava/util/List<Ltest/base/Outer\$Inner<Ljava/lang/Integer;>;>;>;",
            null,
        )
        val qual = qualifiedGeneric.visitAnnotation("Ltest/base/CustomQualifier;", true)
        qual.visit("key", "alpha")
        qual.visitEnum("mode", "Ltest/base/Mode;", "FAST")
        qual.visitEnd()
        qualifiedGeneric.visitEnd()

        cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            "rawPayload",
            "()[B",
            null,
            null,
        ).visitEnd()

        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun generateQualifierAnnotation(internalName: String): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_INTERFACE or Opcodes.ACC_ABSTRACT or
                Opcodes.ACC_ANNOTATION,
            internalName,
            null,
            "java/lang/Object",
            arrayOf("java/lang/annotation/Annotation"),
        )
        cw.visitAnnotation("Ljavax/inject/Qualifier;", true).visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun generateEnum(internalName: String): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_FINAL or Opcodes.ACC_ENUM,
            internalName,
            null,
            "java/lang/Enum",
            null,
        )
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun generateEmptyClass(internalName: String): ByteArray =
        generateSubclass(internalName, "java/lang/Object")

    private fun generateSubclass(internalName: String, superName: String): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(Opcodes.V17, Opcodes.ACC_PUBLIC, internalName, null, superName, null)
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun generateNestedClass(outerInternal: String, innerSimple: String): ByteArray {
        val full = "$outerInternal\$$innerSimple"
        val cw = ClassWriter(0)
        cw.visit(Opcodes.V17, Opcodes.ACC_PUBLIC, full, null, "java/lang/Object", null)
        cw.visitInnerClass(
            full,
            outerInternal,
            innerSimple,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_STATIC,
        )
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun generateInjectorInterface(
        internalName: String,
        methodName: String,
        targetInternal: String,
    ): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(
            Opcodes.V17,
            Opcodes.ACC_PUBLIC or Opcodes.ACC_INTERFACE or Opcodes.ACC_ABSTRACT,
            internalName,
            null,
            "java/lang/Object",
            null,
        )
        cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            methodName,
            "(L$targetInternal;)V",
            null,
            null,
        ).visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun generateAggregatedDep(
        internalName: String,
        components: List<String>,
        module: String? = null,
        entryPoint: String? = null,
        replaces: List<String> = emptyList(),
    ): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(Opcodes.V17, Opcodes.ACC_PUBLIC, internalName, null, "java/lang/Object", null)
        val ann = cw.visitAnnotation(
            "Ldagger/hilt/processor/internal/aggregateddeps/AggregatedDeps;",
            false,
        )
        val compArr = ann.visitArray("components")
        for (c in components) {
            compArr.visit(null, c)
        }
        compArr.visitEnd()
        if (module != null) {
            val modArr = ann.visitArray("modules")
            modArr.visit(null, module)
            modArr.visitEnd()
        }
        if (entryPoint != null) {
            val epArr = ann.visitArray("entryPoints")
            epArr.visit(null, entryPoint)
            epArr.visitEnd()
        }
        if (replaces.isNotEmpty()) {
            val repArr = ann.visitArray("replaces")
            for (r in replaces) {
                repArr.visit(null, r)
            }
            repArr.visitEnd()
        }
        ann.visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun writeJar(path: Path, entries: Map<String, ByteArray>) {
        JarOutputStream(Files.newOutputStream(path)).use { jos ->
            for ((name, bytes) in entries) {
                jos.putNextEntry(JarEntry(name))
                jos.write(bytes)
                jos.closeEntry()
            }
        }
    }

    private fun readTextEntries(jarPath: Path): Map<String, String> {
        val out = linkedMapOf<String, String>()
        JarFile(jarPath.toFile()).use { jar ->
            val entries = jar.entries()
            while (entries.hasMoreElements()) {
                val entry = entries.nextElement()
                if (!entry.isDirectory) {
                    out[entry.name] = jar.getInputStream(entry).use {
                        String(it.readAllBytes(), StandardCharsets.UTF_8)
                    }
                }
            }
        }
        return out
    }
}
