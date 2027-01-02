package buildtools.hilt

import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.util.jar.JarEntry
import java.util.jar.JarFile
import java.util.jar.JarOutputStream
import org.objectweb.asm.ClassWriter
import org.objectweb.asm.Opcodes
import org.objectweb.asm.Type

/** Shared synthetic bytecode and JAR fixtures for `tools/hilt-bridge/feature` unit tests. */
internal object FeatureBridgeTestFixtures {
    fun writeJar(path: Path, entries: Map<String, ByteArray>) {
        JarOutputStream(Files.newOutputStream(path)).use { jos ->
            for ((name, bytes) in entries) {
                jos.putNextEntry(JarEntry(name))
                jos.write(bytes)
                jos.closeEntry()
            }
        }
    }

    fun readTextEntries(jarPath: Path): Map<String, String> {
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

    fun emptyClass(internalName: String): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(Opcodes.V17, Opcodes.ACC_PUBLIC, internalName, null, "java/lang/Object", null)
        cw.visitEnd()
        return cw.toByteArray()
    }

    fun nestedClass(outerInternal: String, innerSimple: String): ByteArray {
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

    fun qualifierAnnotation(internalName: String): ByteArray {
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

    fun enumClass(internalName: String): ByteArray {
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

    fun injectorInterface(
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

    fun viewModelKeyModule(outerInternal: String, viewModelInternal: String): ByteArray {
        val full = "$outerInternal\$KeyModule"
        val cw = ClassWriter(0)
        cw.visit(Opcodes.V17, Opcodes.ACC_PUBLIC, full, null, "java/lang/Object", null)
        cw.visitInnerClass(
            full,
            outerInternal,
            "KeyModule",
            Opcodes.ACC_PUBLIC or Opcodes.ACC_STATIC,
        )
        cw.visitMethod(Opcodes.ACC_PUBLIC or Opcodes.ACC_STATIC, "provide", "()Z", null, null)
            .apply {
                visitAnnotation("Ldagger/multibindings/LazyClassKey;", true).apply {
                    visit("value", Type.getObjectType(viewModelInternal))
                    visitEnd()
                }
                visitEnd()
            }
        cw.visitEnd()
        return cw.toByteArray()
    }

    fun aggregatedDep(
        internalName: String,
        components: List<String>,
        module: String? = null,
        entryPoint: String? = null,
        replaces: List<String> = emptyList(),
        test: String? = null,
    ): ByteArray {
        val cw = ClassWriter(0)
        cw.visit(Opcodes.V17, Opcodes.ACC_PUBLIC, internalName, null, "java/lang/Object", null)
        val ann = cw.visitAnnotation(
            "Ldagger/hilt/processor/internal/aggregateddeps/AggregatedDeps;",
            false,
        )
        ann.visitArray("components").apply {
            components.forEach { visit(null, it) }
            visitEnd()
        }
        if (module != null) {
            ann.visitArray("modules").apply {
                visit(null, module)
                visitEnd()
            }
        }
        if (entryPoint != null) {
            ann.visitArray("entryPoints").apply {
                visit(null, entryPoint)
                visitEnd()
            }
        }
        if (replaces.isNotEmpty()) {
            ann.visitArray("replaces").apply {
                replaces.forEach { visit(null, it) }
                visitEnd()
            }
        }
        if (test != null) {
            ann.visit("test", test)
        }
        ann.visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }

    fun singleMethodEntryPoint(
        internalName: String,
        componentInternal: String,
        methodName: String,
        methodDesc: String,
        methodSig: String? = null,
        markerAnnotationDesc: String? = null,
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
        cw.visitAnnotation("Ldagger/hilt/EntryPoint;", false).visitEnd()
        if (markerAnnotationDesc != null) {
            cw.visitAnnotation(markerAnnotationDesc, false).visitEnd()
        }
        cw.visitAnnotation("Ldagger/hilt/InstallIn;", false).apply {
            visitArray("value").apply {
                visit(null, Type.getObjectType(componentInternal))
                visitEnd()
            }
            visitEnd()
        }
        cw.visitMethod(
            Opcodes.ACC_PUBLIC or Opcodes.ACC_ABSTRACT,
            methodName,
            methodDesc,
            methodSig,
            null,
        ).visitEnd()
        cw.visitEnd()
        return cw.toByteArray()
    }
}
