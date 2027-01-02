package buildtools.hilt

import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
import dagger.hilt.android.plugin.transform.AndroidEntryPointClassVisitor
import java.io.BufferedOutputStream
import java.io.File
import java.io.FileOutputStream
import java.nio.file.Files
import java.nio.file.Path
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
 * Rewrites @HiltAndroidApp / @AndroidEntryPoint superclasses to Hilt_*, optionally rewrites
 * Split `Hilt_*` injector call sites and `getDefaultViewModelProviderFactory()` hooks, and
 * skips ASM parsing for non-`Hilt_*` classpath classes.
 */
object HiltTransformMain {
    private const val HILT_CLASS_PREFIX = "Hilt_"

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val parser = ArgParser.parse(rawArgs)
        val inputJars = parser.files("--input-jar")
        val classpathJars = parser.files("--classpath-jar")
        val targetJar = parser.requirePath("--out-jar")
        val abiInputJar = parser.path("--abi-input-jar")
        val abiOutJar = parser.path("--abi-out-jar")
        val injectorHookRaw = parser.string("--feature-injector-hook", "")
        val viewModelFactoryHookRaw = parser.string("--feature-viewmodel-factory-hook", "")
        parser.requireAllConsumed()
        require((abiInputJar == null) == (abiOutJar == null)) {
            "--abi-input-jar and --abi-out-jar must be provided together"
        }

        val injectorHook = injectorHookRaw.takeIf { it.isNotEmpty() }
            ?.let { HookSpec.parse(it, "--feature-injector-hook") }
        val viewModelFactoryHook = viewModelFactoryHookRaw.takeIf { it.isNotEmpty() }
            ?.let { HookSpec.parse(it, "--feature-viewmodel-factory-hook") }

        val entries = TreeMap<String, ByteArray>()
        val allClassFqns = hashSetOf<String>()
        val instrumentablePaths = hashSetOf<String>()
        val onReceiveMarkedFqns = hashSetOf<String>()

        for (jar in inputJars) {
            scanInputJar(jar, entries, allClassFqns, instrumentablePaths, onReceiveMarkedFqns)
        }
        for (jar in classpathJars) {
            scanClasspathJar(jar, allClassFqns, onReceiveMarkedFqns)
        }

        writeTransformedJar(
            targetJar = targetJar,
            entries = entries,
            allClassFqns = allClassFqns,
            instrumentablePaths = instrumentablePaths,
            onReceiveMarkedFqns = onReceiveMarkedFqns,
            injectorHook = injectorHook,
            viewModelFactoryHook = viewModelFactoryHook,
        )
        if (abiInputJar != null && abiOutJar != null) {
            transformAbiJar(
                abiInputJar = abiInputJar,
                abiOutJar = abiOutJar,
                allClassFqns = allClassFqns,
                instrumentablePaths = instrumentablePaths,
                onReceiveMarkedFqns = onReceiveMarkedFqns,
            )
        }
    }

    private fun transformAbiJar(
        abiInputJar: Path,
        abiOutJar: Path,
        allClassFqns: Set<String>,
        instrumentablePaths: Set<String>,
        onReceiveMarkedFqns: Set<String>,
    ) {
        val abiEntries = TreeMap<String, ByteArray>()
        ZipInputStream(Files.newInputStream(abiInputJar)).use { zis ->
            while (true) {
                val ze = zis.nextEntry ?: break
                if (ze.isDirectory) continue
                abiEntries.putIfAbsent(ze.name, zis.readAllBytes())
            }
        }
        writeTransformedJar(
            targetJar = abiOutJar,
            entries = abiEntries,
            allClassFqns = allClassFqns,
            instrumentablePaths = instrumentablePaths,
            onReceiveMarkedFqns = onReceiveMarkedFqns,
            injectorHook = null,
            viewModelFactoryHook = null,
        )
    }

    private fun scanInputJar(
        jar: File,
        entries: MutableMap<String, ByteArray>,
        allClassFqns: MutableSet<String>,
        instrumentablePaths: MutableSet<String>,
        onReceiveMarkedFqns: MutableSet<String>,
    ) {
        val entryPointAnns = AndroidEntryPointClassVisitor.ANDROID_ENTRY_POINT_ANNOTATIONS
        ZipInputStream(Files.newInputStream(jar.toPath())).use { zis ->
            while (true) {
                val ze = zis.nextEntry ?: break
                if (ze.isDirectory) continue
                val name = ze.name
                if (name in entries) continue
                val bytes = zis.readAllBytes()
                entries[name] = bytes
                if (!name.endsWith(".class")) continue

                inspectClassAnnotations(
                    bytes = bytes,
                    entryPath = name,
                    entryPointAnns = entryPointAnns,
                    allClassFqns = allClassFqns,
                    instrumentablePaths = instrumentablePaths,
                    onReceiveMarkedFqns = onReceiveMarkedFqns,
                )
            }
        }
    }

    // AndroidEntryPointClassVisitor only queries hasOnReceiveBytecodeInjectionMarker() for
    // generated `Hilt_*` superclasses; non-`Hilt_*` classpath classes only need their FQN.
    private fun scanClasspathJar(
        jar: File,
        allClassFqns: MutableSet<String>,
        onReceiveMarkedFqns: MutableSet<String>,
    ) {
        ZipInputStream(Files.newInputStream(jar.toPath())).use { zis ->
            while (true) {
                val ze = zis.nextEntry ?: break
                if (ze.isDirectory) continue
                val name = ze.name
                if (!name.endsWith(".class")) continue
                val fqn = name.removeSuffix(".class").replace('/', '.')
                allClassFqns += fqn
                val simpleName = name.substringAfterLast('/')
                if (!simpleName.startsWith(HILT_CLASS_PREFIX)) continue

                inspectClassAnnotations(
                    bytes = zis.readAllBytes(),
                    entryPath = name,
                    entryPointAnns = emptySet(),
                    allClassFqns = allClassFqns,
                    instrumentablePaths = null,
                    onReceiveMarkedFqns = onReceiveMarkedFqns,
                )
            }
        }
    }

    private fun inspectClassAnnotations(
        bytes: ByteArray,
        entryPath: String,
        entryPointAnns: Set<String>,
        allClassFqns: MutableSet<String>,
        instrumentablePaths: MutableSet<String>?,
        onReceiveMarkedFqns: MutableSet<String>,
    ) {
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
                        instrumentablePaths += entryPath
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

    private fun writeTransformedJar(
        targetJar: Path,
        entries: Map<String, ByteArray>,
        allClassFqns: Set<String>,
        instrumentablePaths: Set<String>,
        onReceiveMarkedFqns: Set<String>,
        injectorHook: HookSpec?,
        viewModelFactoryHook: HookSpec?,
    ) {
        Files.createDirectories(targetJar.toAbsolutePath().parent)
        JarOutputStream(BufferedOutputStream(FileOutputStream(targetJar.toFile()))).use { jos ->
            for ((entryPath, raw) in entries) {
                var outBytes = if (entryPath in instrumentablePaths) {
                    rewriteSuperclass(entryPath, raw, allClassFqns, onReceiveMarkedFqns)
                } else {
                    raw
                }
                if (entryPath.endsWith(".class") &&
                    (injectorHook != null || viewModelFactoryHook != null)
                ) {
                    outBytes = FeatureHiltBytecodeRewriter.rewriteIfNeeded(
                        classBytes = outBytes,
                        injectorHook = injectorHook,
                        viewModelFactoryHook = viewModelFactoryHook,
                    )
                }
                val outEntry = JarEntry(entryPath).apply {
                    timeLocal = BridgeSupport.FIXED_ZIP_TIME
                }
                jos.putNextEntry(outEntry)
                jos.write(outBytes)
                jos.closeEntry()
            }
        }
    }

    private fun rewriteSuperclass(
        entryPath: String,
        raw: ByteArray,
        allClassFqns: Set<String>,
        onReceiveMarkedFqns: Set<String>,
    ): ByteArray {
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
        return rewritten
    }
}
