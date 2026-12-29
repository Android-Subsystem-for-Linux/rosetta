package buildtools.hilt

import dagger.hilt.processor.internal.root.ir.AggregatedDepsIr
import dagger.hilt.processor.internal.root.ir.AggregatedRootIr
import java.lang.reflect.Proxy
import java.nio.file.Files
import java.nio.file.Path
import java.util.jar.JarEntry
import java.util.jar.JarOutputStream
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.objectweb.asm.ClassWriter
import org.objectweb.asm.Opcodes
import org.objectweb.asm.Type
import org.slf4j.Logger

class FeatureBridgeScannerTest {
    @Test
    fun filtersNonAggregatedPackagesBeforeInvokingHiltAggregator() {
        val workDir = Files.createTempDirectory("hilt-scanner-test-")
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
                        "Lkotlin/jvm/internal/SourceDebugExtension;",
                    ),
                    "TopLevel.class" to generateAnnotatedClass(
                        "TopLevel",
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
            writeJar(
                jar2,
                mapOf(
                    "hilt_aggregated_deps/_test_SampleModule.class" to depBytes,
                ),
            )

            val warnings = mutableListOf<String>()
            val aggregator = FeatureBridgeScanner.invokeHiltAggregator(
                recordingLogger(warnings),
                listOf(jar1.toFile(), jar2.toFile()),
            )

            assertTrue("Unexpected warnings: $warnings", warnings.isEmpty())
            val deps = FeatureBridgeScanner.readAggregatorSet<AggregatedDepsIr>(
                aggregator,
                "getAggregatedDeps",
            )
            val roots = FeatureBridgeScanner.readAggregatorSet<AggregatedRootIr>(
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
    fun returnsEmptyAggregatorWhenNoAggregatedClassesPresent() {
        val workDir = Files.createTempDirectory("hilt-scanner-empty-test-")
        try {
            val jar = workDir.resolve("plain.jar")
            writeJar(
                jar,
                mapOf(
                    "com/example/Plain.class" to generateAnnotatedClass(
                        "com/example/Plain",
                        "Lkotlin/Metadata;",
                    ),
                ),
            )
            val warnings = mutableListOf<String>()
            val aggregator = FeatureBridgeScanner.invokeHiltAggregator(
                recordingLogger(warnings),
                listOf(jar.toFile()),
            )

            assertTrue("Unexpected warnings: $warnings", warnings.isEmpty())
            val deps = FeatureBridgeScanner.readAggregatorSet<AggregatedDepsIr>(
                aggregator,
                "getAggregatedDeps",
            )
            assertTrue(deps.isEmpty())
        } finally {
            workDir.toFile().deleteRecursively()
        }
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
