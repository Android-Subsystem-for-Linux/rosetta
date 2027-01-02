package buildtools.hilt

import com.squareup.javapoet.ClassName
import dagger.hilt.processor.internal.root.ir.AggregatedDepsIr
import dagger.hilt.processor.internal.root.ir.AggregatedRootIr
import dagger.hilt.processor.internal.root.ir.ComponentTreeDepsIr
import java.lang.reflect.Proxy
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.jar.JarEntry
import java.util.jar.JarOutputStream
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.objectweb.asm.ClassReader
import org.objectweb.asm.ClassWriter
import org.objectweb.asm.Opcodes
import org.objectweb.asm.Type
import org.slf4j.Logger

class HiltAggregateMainTest {
    @Test
    fun filtersNonAggregatedPackagesBeforeInvokingHiltAggregator() {
        val workDir = Files.createTempDirectory("hilt-agg-filter-test-")
        try {
            val jar1 = workDir.resolve("app.jar")
            val jar2 = workDir.resolve("dup.jar")
            val depBytes = generateAggregatedDep(
                internalName = "hilt_aggregated_deps/_test_SampleModule",
                component = "dagger.hilt.components.SingletonComponent",
                module = "test.SampleModule",
            )
            val rootBytes = generateAggregatedRoot(
                internalName = "dagger/hilt/internal/aggregatedroot/codegen/_test_SampleApp",
                root = "test.SampleApp",
                rootPackage = "test",
            )

            writeJar(
                jar1,
                mapOf(
                    "kotlinx/coroutines/Dispatchers.class" to generateAnnotatedClass(
                        "kotlinx/coroutines/Dispatchers",
                        "Lkotlin/Metadata;",
                    ),
                    "com/example/my_hilt_aggregated_deps/Fake.class" to generateAnnotatedClass(
                        "com/example/my_hilt_aggregated_deps/Fake",
                        "Lkotlin/Metadata;",
                    ),
                    "hilt_aggregated_deps/_test_SampleModule.class" to depBytes,
                    "dagger/hilt/internal/aggregatedroot/codegen/_test_SampleApp.class" to
                        rootBytes,
                ),
            )
            writeJar(jar2, mapOf("hilt_aggregated_deps/_test_SampleModule.class" to depBytes))

            val warnings = mutableListOf<String>()
            val aggregator = HiltAggregateMain.invokeHiltAggregator(
                recordingLogger(warnings),
                listOf(jar1.toFile(), jar2.toFile()),
            )

            assertTrue("Unexpected warnings: $warnings", warnings.isEmpty())
            val deps = HiltAggregateMain.readAggregatorSet<AggregatedDepsIr>(
                aggregator,
                "getAggregatedDeps",
            )
            val roots = HiltAggregateMain.readAggregatorSet<AggregatedRootIr>(
                aggregator,
                "getAggregatedRoots",
            )
            assertEquals(setOf("test.SampleModule"), deps.mapNotNull { it.module }.toSet())
            assertEquals(setOf("test.SampleApp"), roots.map { it.root.canonicalName() }.toSet())
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    @Test
    fun injectsPerTreeActivityRetainedComponentModuleOnlyForAndroidRoots() {
        val workDir = Files.createTempDirectory("hilt-agg-retained-test-")
        try {
            val retainedDefineDep = ClassName.get(
                "dagger.hilt.processor.internal.definecomponent.codegen",
                "_dagger_hilt_android_components_ActivityRetainedComponent",
            )
            val rootA = emptyTreeDeps("com.example.a", "AppA", setOf(retainedDefineDep))
            val rootB = emptyTreeDeps("com.example.b", "AppB", setOf(retainedDefineDep))
            val jvmRoot = emptyTreeDeps("com.example.jvm", "JvmApp", emptySet())

            val enrichedA = HiltAggregateMain.injectActivityRetainedComponentModule(rootA, workDir)
            val enrichedB = HiltAggregateMain.injectActivityRetainedComponentModule(rootB, workDir)
            val enrichedJvm =
                HiltAggregateMain.injectActivityRetainedComponentModule(jvmRoot, workDir)

            assertEquals(
                setOf(
                    ClassName.get(
                        "hilt_aggregated_deps",
                        "_com_example_a_AppA_ActivityRetainedComponentModule",
                    ),
                ),
                enrichedA.aggregatedDeps,
            )
            assertEquals(
                setOf(
                    ClassName.get(
                        "hilt_aggregated_deps",
                        "_com_example_b_AppB_ActivityRetainedComponentModule",
                    ),
                ),
                enrichedB.aggregatedDeps,
            )
            assertTrue(enrichedJvm.aggregatedDeps.isEmpty())
            assertGeneratedRetainedBridgeFiles(workDir)
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    @Test
    fun transformMainSkipsAsmForNonHiltClasspathAndRewritesAbiJarSuperclasses() {
        val workDir = Files.createTempDirectory("hilt-transform-cp-test-")
        try {
            val inputJar = workDir.resolve("in.jar")
            val abiInputJar = workDir.resolve("in.abi.jar")
            val cpJar = workDir.resolve("cp.jar")
            val outJar = workDir.resolve("out.jar")
            val abiOutJar = workDir.resolve("out.abi.jar")

            val entryPointBytes = generateAnnotatedClass(
                "sample/MyActivity",
                "Ldagger/hilt/android/AndroidEntryPoint;",
            )
            val abiEntryPointBytes = generateCodeLessAbiClass(
                "sample/MyActivity",
                "Ldagger/hilt/android/AndroidEntryPoint;",
            )
            val hiltSuperBytes = generateAnnotatedClass("sample/Hilt_MyActivity")
            writeJar(inputJar, mapOf("sample/MyActivity.class" to entryPointBytes))
            writeJar(abiInputJar, mapOf("sample/MyActivity.class" to abiEntryPointBytes))
            writeJar(
                cpJar,
                mapOf(
                    "sample/Hilt_MyActivity.class" to hiltSuperBytes,
                    // Invalid bytecode for a non-Hilt classpath class: if HiltTransformMain
                    // parses it with ASM ClassReader, the test fails immediately.
                    "thirdparty/HugeLibrary.class" to byteArrayOf(0x00, 0x01, 0x02),
                ),
            )

            HiltTransformMain.main(
                arrayOf(
                    "--input-jar",
                    inputJar.toString(),
                    "--classpath-jar",
                    cpJar.toString(),
                    "--out-jar",
                    outJar.toString(),
                    "--abi-input-jar",
                    abiInputJar.toString(),
                    "--abi-out-jar",
                    abiOutJar.toString(),
                ),
            )

            for (jarPath in listOf(outJar, abiOutJar)) {
                java.util.jar.JarFile(jarPath.toFile()).use { jar ->
                    val transformed = jar.getInputStream(jar.getJarEntry("sample/MyActivity.class"))
                        .use { it.readBytes() }
                    assertEquals("sample/Hilt_MyActivity", ClassReader(transformed).superName)
                }
            }
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    private fun emptyTreeDeps(
        pkg: String,
        prefix: String,
        defineComponentDeps: Set<ClassName>,
    ): ComponentTreeDepsIr = ComponentTreeDepsIr(
        name = ClassName.get(pkg, "${prefix}_ComponentTreeDeps"),
        rootDeps = emptySet(),
        defineComponentDeps = defineComponentDeps,
        aliasOfDeps = emptySet(),
        aggregatedDeps = emptySet(),
        uninstallModulesDeps = emptySet(),
        earlyEntryPointDeps = emptySet(),
    )

    private fun assertGeneratedRetainedBridgeFiles(workDir: Path) {
        val modASrc = Files.readString(
            workDir.resolve("com/example/a/AppA_ActivityRetainedComponentModule.java"),
            StandardCharsets.UTF_8,
        )
        assertTrue(modASrc.contains("@Module"))
        assertTrue(modASrc.contains("@DisableInstallInCheck"))
        assertTrue(modASrc.contains("@Binds"))
        assertTrue(modASrc.contains("ActivityRetainedComponent bindActivityRetainedComponent("))
        assertTrue(modASrc.contains("AppA_HiltComponents.ActivityRetainedC component"))

        val depASrc = Files.readString(
            workDir.resolve(
                "hilt_aggregated_deps/_com_example_a_AppA_ActivityRetainedComponentModule.java",
            ),
            StandardCharsets.UTF_8,
        )
        assertTrue(
            depASrc.contains(
                "components = \"dagger.hilt.android.components.ActivityRetainedComponent\"",
            ),
        )
        assertTrue(
            depASrc.contains(
                "modules = \"com.example.a.AppA_ActivityRetainedComponentModule\"",
            ),
        )
        assertFalse(
            Files.exists(
                workDir.resolve("com/example/jvm/JvmApp_ActivityRetainedComponentModule.java"),
            ),
        )
    }

    private fun generateCodeLessAbiClass(
        internalName: String,
        vararg annotationDescriptors: String,
    ): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(Opcodes.V17, Opcodes.ACC_PUBLIC, internalName, null, "java/lang/Object", null)
        for (desc in annotationDescriptors) {
            cw.visitAnnotation(desc, true).visitEnd()
        }
        // Emulates kotlinc jvm-abi-gen: concrete method declaration with stripped Code attribute.
        cw.visitMethod(Opcodes.ACC_PUBLIC, "onCreate", "()V", null, null).visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun recordingLogger(warnings: MutableList<String>): Logger = Proxy.newProxyInstance(
        Logger::class.java.classLoader,
        arrayOf(Logger::class.java),
    ) { _, method, args ->
        if (method.name == "warn") {
            warnings += args?.joinToString(" ") ?: ""
        }
        when (method.returnType) {
            Boolean::class.javaPrimitiveType -> false
            String::class.java -> "test"
            else -> null
        }
    } as Logger

    private fun generateAnnotatedClass(
        internalName: String,
        vararg annotationDescriptors: String,
    ): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(Opcodes.V17, Opcodes.ACC_PUBLIC, internalName, null, "java/lang/Object", null)
        for (desc in annotationDescriptors) {
            cw.visitAnnotation(desc, true).visitEnd()
        }
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun generateAggregatedDep(
        internalName: String,
        component: String,
        module: String,
    ): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(Opcodes.V17, Opcodes.ACC_PUBLIC, internalName, null, "java/lang/Object", null)
        val ann = cw.visitAnnotation(
            "Ldagger/hilt/processor/internal/aggregateddeps/AggregatedDeps;",
            false,
        )
        ann.visitArray("components").apply {
            visit(null, component)
            visitEnd()
        }
        ann.visitArray("modules").apply {
            visit(null, module)
            visitEnd()
        }
        ann.visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }

    private fun generateAggregatedRoot(
        internalName: String,
        root: String,
        rootPackage: String,
    ): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(Opcodes.V17, Opcodes.ACC_PUBLIC, internalName, null, "java/lang/Object", null)
        val ann = cw.visitAnnotation(
            "Ldagger/hilt/internal/aggregatedroot/AggregatedRoot;",
            false,
        )
        ann.visit("root", root)
        ann.visit("rootPackage", rootPackage)
        ann.visit("originatingRoot", root)
        ann.visit("originatingRootPackage", rootPackage)
        ann.visit("rootAnnotation", Type.getObjectType("dagger/hilt/android/HiltAndroidApp"))
        ann.visitArray("rootSimpleNames").apply {
            visit(null, root.substringAfterLast('.'))
            visitEnd()
        }
        ann.visitArray("originatingRootSimpleNames").apply {
            visit(null, root.substringAfterLast('.'))
            visitEnd()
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
}
