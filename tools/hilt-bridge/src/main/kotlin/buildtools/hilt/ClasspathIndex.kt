package buildtools.hilt

import com.squareup.javapoet.ClassName
import java.io.File
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import org.objectweb.asm.AnnotationVisitor
import org.objectweb.asm.ClassReader
import org.objectweb.asm.ClassVisitor
import org.objectweb.asm.Opcodes

/**
 * Indexed read-only view over input and classpath JARs for fast ASM inspection of classes,
 * nested class hierarchies, `@Qualifier` meta-annotations, and inheritance depths.
 */
class ClasspathIndex(jars: List<File>) : AutoCloseable {
    private data class ClassLocation(val zipFile: ZipFile, val entry: ZipEntry)

    private val openZips = mutableListOf<ZipFile>()
    private val locations = HashMap<String, ClassLocation>()
    private val classNameCache = HashMap<String, ClassName>()
    private val qualifierCache = HashMap<String, Boolean>()
    private val superNameCache = HashMap<String, String?>()

    init {
        for (jar in jars) {
            if (!jar.isFile) continue
            val zip = ZipFile(jar)
            openZips += zip
            val entries = zip.entries()
            while (entries.hasMoreElements()) {
                val entry = entries.nextElement()
                val name = entry.name
                if (!entry.isDirectory && name.endsWith(".class")) {
                    val internalName = name.removeSuffix(".class")
                    locations.putIfAbsent(internalName, ClassLocation(zip, entry))
                }
            }
        }
    }

    fun findBytes(internalName: String): ByteArray? {
        val loc = locations[internalName] ?: return null
        return loc.zipFile.getInputStream(loc.entry).use { it.readBytes() }
    }

    fun findInternalNameByFqcn(fqcn: String): String? {
        val candidate = fqcn.replace('.', '/')
        if (candidate in locations) return candidate
        var current = candidate
        while (true) {
            val slash = current.lastIndexOf('/')
            if (slash < 0) return null
            current = current.substring(0, slash) + '$' + current.substring(slash + 1)
            if (current in locations) return current
        }
    }

    fun resolveClassName(internalName: String): ClassName =
        classNameCache.getOrPut(internalName) { computeClassName(internalName) }

    fun resolveClassNameByFqcn(fqcn: String): ClassName {
        val internal = findInternalNameByFqcn(fqcn)
        if (internal != null) {
            return resolveClassName(internal)
        }
        val lastDot = fqcn.lastIndexOf('.')
        return if (lastDot < 0) {
            ClassName.get("", fqcn)
        } else {
            ClassName.get(fqcn.substring(0, lastDot), fqcn.substring(lastDot + 1))
        }
    }

    fun isQualifierAnnotation(annotationDescriptor: String): Boolean {
        if (!annotationDescriptor.startsWith("L") || !annotationDescriptor.endsWith(";")) {
            return false
        }
        val internalName = annotationDescriptor.substring(1, annotationDescriptor.length - 1)
        return qualifierCache.getOrPut(internalName) {
            val bytes = findBytes(internalName) ?: return@getOrPut false
            var qualifier = false
            ClassReader(bytes).accept(
                object : ClassVisitor(Opcodes.ASM9) {
                    override fun visitAnnotation(
                        descriptor: String,
                        visible: Boolean,
                    ): AnnotationVisitor? {
                        if (descriptor == JAVAX_QUALIFIER_DESC ||
                            descriptor == JAKARTA_QUALIFIER_DESC
                        ) {
                            qualifier = true
                        }
                        return null
                    }
                },
                ClassReader.SKIP_CODE or ClassReader.SKIP_DEBUG or ClassReader.SKIP_FRAMES,
            )
            qualifier
        }
    }

    fun superclassDepth(internalName: String): Int {
        var depth = 0
        var current: String? = internalName
        val visited = HashSet<String>()
        while (current != null && current != OBJECT_INTERNAL_NAME && visited.add(current)) {
            depth += 1
            current = readSuperName(current)
        }
        return depth
    }

    override fun close() {
        for (zip in openZips) {
            zip.close()
        }
        openZips.clear()
    }

    private fun readSuperName(internalName: String): String? =
        superNameCache.getOrPut(internalName) {
            val bytes = findBytes(internalName) ?: return@getOrPut null
            ClassReader(bytes).superName
        }

    private fun computeClassName(internalName: String): ClassName {
        val bytes = findBytes(internalName)
        if (bytes != null) {
            val innerMap = HashMap<String, Pair<String, String>>()
            ClassReader(bytes).accept(
                object : ClassVisitor(Opcodes.ASM9) {
                    override fun visitInnerClass(
                        name: String,
                        outerName: String?,
                        innerName: String?,
                        access: Int,
                    ) {
                        if (outerName != null && innerName != null) {
                            innerMap[name] = outerName to innerName
                        }
                    }
                },
                ClassReader.SKIP_CODE or ClassReader.SKIP_DEBUG or ClassReader.SKIP_FRAMES,
            )
            val nestedParts = ArrayDeque<String>()
            var cursor = internalName
            val seen = HashSet<String>()
            while (seen.add(cursor)) {
                val pair = innerMap[cursor] ?: break
                nestedParts.addFirst(pair.second)
                cursor = pair.first
            }
            if (nestedParts.isNotEmpty()) {
                val pkg = cursor.substringBeforeLast('/', "").replace('/', '.')
                val topLevel = cursor.substringAfterLast('/')
                return ClassName.get(pkg, topLevel, *nestedParts.toTypedArray())
            }
        }
        val pkg = internalName.substringBeforeLast('/', "").replace('/', '.')
        val rawSimple = internalName.substringAfterLast('/')
        return ClassName.get(pkg, rawSimple)
    }

    companion object {
        private const val JAVAX_QUALIFIER_DESC = "Ljavax/inject/Qualifier;"
        private const val JAKARTA_QUALIFIER_DESC = "Ljakarta/inject/Qualifier;"
        private const val OBJECT_INTERNAL_NAME = "java/lang/Object"
    }
}
