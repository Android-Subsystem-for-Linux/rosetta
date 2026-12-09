package buildtools.hilt

import dagger.hilt.android.plugin.transform.AndroidEntryPointClassVisitor
import java.io.BufferedOutputStream
import java.io.File
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.time.LocalDateTime
import java.util.TreeMap
import java.util.jar.JarEntry
import java.util.jar.JarOutputStream
import java.util.zip.ZipInputStream
import org.objectweb.asm.AnnotationVisitor
import org.objectweb.asm.ClassReader
import org.objectweb.asm.ClassVisitor
import org.objectweb.asm.ClassWriter
import org.objectweb.asm.Opcodes
import org.objectweb.asm.Type

/**
 * Deterministic JAR-to-JAR Hilt bytecode transformer (zero AGP/Gradle runtime).
 * Rewrites @HiltAndroidApp / @AndroidEntryPoint superclasses to Hilt_* and deduplicates
 * overlapping generated injector/root classes across KSP and component-generation JARs.
 */
object HiltTransformMain {
    private val FIXED_ZIP_TIME: LocalDateTime = LocalDateTime.of(1980, 1, 1, 0, 0, 0)

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val args = expandArgs(rawArgs)
        val inputJars = mutableListOf<File>()
        val classpathJars = mutableListOf<File>()
        var outJar: Path? = null

        var i = 0
        while (i < args.size) {
            when (val flag = args[i]) {
                "--input-jar" -> inputJars += File(args[++i])
                "--classpath-jar" -> classpathJars += File(args[++i])
                "--out-jar" -> outJar = Path.of(args[++i])
                else -> error("Unknown flag: $flag")
            }
            i++
        }
        val targetJar = requireNotNull(outJar) { "Missing --out-jar" }

        val entries = TreeMap<String, ByteArray>()
        val allClassFqns = hashSetOf<String>()
        val instrumentablePaths = hashSetOf<String>()
        val onReceiveMarkedFqns = hashSetOf<String>()

        for (jar in inputJars) {
            scanJar(jar, entries, allClassFqns, instrumentablePaths, onReceiveMarkedFqns)
        }
        for (jar in classpathJars) {
            scanJar(jar, null, allClassFqns, null, onReceiveMarkedFqns)
        }

        writeTransformedJar(
            targetJar,
            entries,
            allClassFqns,
            instrumentablePaths,
            onReceiveMarkedFqns,
        )
    }

    private fun scanJar(
        jar: File,
        entries: MutableMap<String, ByteArray>?,
        allClassFqns: MutableSet<String>,
        instrumentablePaths: MutableSet<String>?,
        onReceiveMarkedFqns: MutableSet<String>,
    ) {
        val entryPointAnns = AndroidEntryPointClassVisitor.ANDROID_ENTRY_POINT_ANNOTATIONS
        ZipInputStream(Files.newInputStream(jar.toPath())).use { zis ->
            while (true) {
                val ze = zis.nextEntry ?: break
                if (ze.isDirectory) continue
                val name = ze.name
                if (entries != null && name in entries) continue
                val bytes = zis.readAllBytes()
                if (entries != null) entries[name] = bytes
                if (!name.endsWith(".class")) continue

                ClassReader(bytes).accept(
                    object : ClassVisitor(Opcodes.ASM9) {
                        private var classFqn = ""

                        override fun visit(
                            version: Int,
                            access: Int,
                            clsName: String,
                            signature: String?,
                            superName: String?,
                            interfaces: Array<String>?,
                        ) {
                            classFqn = clsName.replace('/', '.')
                            allClassFqns += classFqn
                        }

                        override fun visitAnnotation(
                            descriptor: String,
                            visible: Boolean,
                        ): AnnotationVisitor? {
                            val fqn = Type.getType(descriptor).className
                            if (instrumentablePaths != null && fqn in entryPointAnns) {
                                instrumentablePaths += name
                            }
                            if (fqn == AndroidEntryPointClassVisitor.ON_RECEIVE_MARKER_ANNOTATION) {
                                onReceiveMarkedFqns += classFqn
                            }
                            return null
                        }
                    },
                    ClassReader.SKIP_CODE or ClassReader.SKIP_DEBUG or ClassReader.SKIP_FRAMES,
                )
            }
        }
    }

    private fun writeTransformedJar(
        targetJar: Path,
        entries: Map<String, ByteArray>,
        allClassFqns: Set<String>,
        instrumentablePaths: Set<String>,
        onReceiveMarkedFqns: Set<String>,
    ) {
        Files.createDirectories(targetJar.toAbsolutePath().parent)
        JarOutputStream(BufferedOutputStream(FileOutputStream(targetJar.toFile()))).use { jos ->
            for ((entryPath, raw) in entries) {
                val outBytes = if (entryPath in instrumentablePaths) {
                    val cr = ClassReader(raw)
                    val cw = ClassWriter(cr, ClassWriter.COMPUTE_MAXS)
                    val visitor = AndroidEntryPointClassVisitor(
                        apiVersion = Opcodes.ASM9,
                        nextClassVisitor = cw,
                        hasOnReceiveBytecodeInjectionMarker = { superFqn ->
                            check(superFqn in allClassFqns) {
                                "Missing Hilt generated superclass: $superFqn"
                            }
                            superFqn in onReceiveMarkedFqns
                        },
                    )
                    cr.accept(visitor, 0)
                    val rewritten = cw.toByteArray()
                    val newSuperFqn = ClassReader(rewritten).superName.replace('/', '.')
                    check(newSuperFqn in allClassFqns) {
                        "Missing Hilt generated superclass $newSuperFqn for $entryPath"
                    }
                    rewritten
                } else {
                    raw
                }
                jos.putNextEntry(JarEntry(entryPath).apply { timeLocal = FIXED_ZIP_TIME })
                jos.write(outBytes)
                jos.closeEntry()
            }
        }
    }

    private fun expandArgs(rawArgs: Array<String>): List<String> = buildList {
        for (arg in rawArgs) {
            if (arg.startsWith("@")) {
                Files.readAllLines(Path.of(arg.substring(1)), StandardCharsets.UTF_8)
                    .map { it.trim() }
                    .filter { it.isNotEmpty() }
                    .forEach(::add)
            } else {
                add(arg)
            }
        }
    }
}
