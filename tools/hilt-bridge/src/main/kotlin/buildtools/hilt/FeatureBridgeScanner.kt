package buildtools.hilt

import com.squareup.javapoet.ClassName
import dagger.hilt.processor.internal.root.ir.AggregatedDepsIr
import java.io.BufferedOutputStream
import java.io.File
import java.nio.file.Files
import java.util.zip.Deflater
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream
import org.objectweb.asm.ClassReader
import org.objectweb.asm.Opcodes
import org.objectweb.asm.Type
import org.objectweb.asm.tree.AnnotationNode
import org.objectweb.asm.tree.ClassNode
import org.slf4j.Logger

/**
 * Scans a Split module's `hilt_aggregated_deps` metadata via Hilt's ASM `Aggregator` and
 * inspects `*_GeneratedInjector` and `--base-entry-point` interfaces via [ClasspathIndex].
 */
object FeatureBridgeScanner {
    private const val GENERATED_INJECTOR_SUFFIX = "_GeneratedInjector"
    private const val HILT_FRAMEWORK_PREFIX = "dagger.hilt."
    private const val ENTRY_POINT_DESC = "Ldagger/hilt/EntryPoint;"
    private const val INSTALL_IN_DESC = "Ldagger/hilt/InstallIn;"

    private val hiltAggregatedPackages: Set<String> by lazy {
        val cls = Class.forName("dagger.hilt.android.plugin.root.AggregatedAnnotation")
        val companion = cls.getField("Companion").get(null)

        @Suppress("UNCHECKED_CAST")
        val packages = companion.javaClass.getMethod("getAGGREGATED_PACKAGES").invoke(companion)
            as List<String>
        packages.toSet()
    }

    // Hilt's Aggregator is declared `internal` in hilt-android-gradle-plugin (public JVM bytecode,
    // inaccessible to external Kotlin compilation units without reflection) and assumes inputs were
    // pre-filtered to `AggregatedAnnotation.AGGREGATED_PACKAGES` by AggregatedPackagesTransform.
    fun invokeHiltAggregator(logger: Logger, inputJars: List<File>): Any {
        val aggregatorClass = Class.forName("dagger.hilt.android.plugin.task.Aggregator")
        val companion = aggregatorClass.getField("Companion").get(null)
        val fromMethod = companion.javaClass.getMethod(
            "from",
            Logger::class.java,
            Int::class.javaPrimitiveType,
            Iterable::class.java,
        )
        val filteredJar = filterAggregatedClasses(inputJars)
        try {
            val inputs = if (filteredJar != null) listOf(filteredJar) else emptyList()
            return requireNotNull(fromMethod.invoke(companion, logger, Opcodes.ASM9, inputs))
        } finally {
            filteredJar?.delete()
        }
    }

    private fun filterAggregatedClasses(inputJars: List<File>): File? {
        val aggregatedPackages = hiltAggregatedPackages
        val seenEntries = HashSet<String>()
        var tempJar: File? = null
        var zos: ZipOutputStream? = null
        try {
            for (jar in inputJars) {
                if (!jar.isFile) continue
                ZipFile(jar).use { zip ->
                    val entries = zip.entries()
                    while (entries.hasMoreElements()) {
                        val entry = entries.nextElement()
                        val name = entry.name
                        if (entry.isDirectory || !name.endsWith(".class")) continue
                        val pkg = name.substringBeforeLast('/', "")
                        if (pkg !in aggregatedPackages || !seenEntries.add(name)) continue
                        if (zos == null) {
                            val file = Files.createTempFile("hilt-aggregated-", ".jar").toFile()
                            tempJar = file
                            zos = ZipOutputStream(BufferedOutputStream(file.outputStream())).apply {
                                setLevel(Deflater.NO_COMPRESSION)
                            }
                        }
                        val out = checkNotNull(zos)
                        out.putNextEntry(ZipEntry(name))
                        zip.getInputStream(entry).use { it.copyTo(out) }
                        out.closeEntry()
                    }
                }
            }
            zos?.close()
            return tempJar
        } catch (t: Throwable) {
            try {
                zos?.close()
            } catch (suppressed: Throwable) {
                t.addSuppressed(suppressed)
            }
            tempJar?.delete()
            throw t
        }
    }

    @Suppress("UNCHECKED_CAST")
    fun <T> readAggregatorSet(aggregator: Any, getterName: String): Set<T> =
        aggregator.javaClass.getMethod(getterName).invoke(aggregator) as Set<T>

    fun scan(
        logger: Logger,
        inputJars: List<File>,
        classpath: ClasspathIndex,
        baseEntryPointFqcns: List<String>,
        packageName: String,
        bridgeName: String,
        contributorInterfaceFqcn: String,
        contextClassFqcn: String,
        viewModelContextClassFqcn: String,
    ): FeatureBridgeModel {
        val rawDeps = readAggregatorSet<AggregatedDepsIr>(
            invokeHiltAggregator(logger, inputJars),
            "getAggregatedDeps",
        )
        val prodDeps = rawDeps.filter { dep ->
            dep.test == null &&
                dep.module?.startsWith(HILT_FRAMEWORK_PREFIX) != true &&
                dep.entryPoint?.startsWith(HILT_FRAMEWORK_PREFIX) != true &&
                dep.componentEntryPoint?.startsWith(HILT_FRAMEWORK_PREFIX) != true
        }
        val replacedModules = prodDeps.flatMapTo(HashSet()) { it.replaces }

        val modulesByTier = linkedMapOf<HiltTier, MutableSet<ClassName>>()
        val injectorsByTier = linkedMapOf<HiltTier, MutableList<FeatureBridgeModel.InjectorSpec>>()
        val entryPointsByTier = linkedMapOf<HiltTier, MutableSet<ClassName>>()
        var hasViewModels = false

        for (dep in prodDeps) {
            val tiers = dep.components.map { compFqcn ->
                requireNotNull(HiltTier.fromComponentFqcn(compFqcn)) {
                    "Unsupported Hilt component '$compFqcn' in ${dep.fqName}"
                }
            }
            val moduleFqcn = dep.module
            if (moduleFqcn != null && moduleFqcn !in replacedModules) {
                val moduleClass = classpath.resolveClassNameByFqcn(moduleFqcn)
                for (tier in tiers) {
                    modulesByTier.computeIfAbsent(tier) { LinkedHashSet() }.add(moduleClass)
                    if (tier == HiltTier.VIEW_MODEL || isViewModelKeyModule(moduleFqcn)) {
                        hasViewModels = true
                    }
                }
            }
            val entryPointFqcn = dep.entryPoint
            if (entryPointFqcn != null) {
                if (entryPointFqcn.endsWith(GENERATED_INJECTOR_SUFFIX)) {
                    for (tier in tiers) {
                        injectorsByTier.computeIfAbsent(tier) { mutableListOf() }
                            .add(inspectGeneratedInjector(entryPointFqcn, tier, classpath))
                    }
                } else {
                    val epClass = classpath.resolveClassNameByFqcn(entryPointFqcn)
                    for (tier in tiers) {
                        entryPointsByTier.computeIfAbsent(tier) { LinkedHashSet() }.add(epClass)
                    }
                }
            }
        }

        val baseEntryPointsByTier =
            linkedMapOf<HiltTier, MutableList<FeatureBridgeModel.BaseEntryPointSpec>>()
        for (fqcn in baseEntryPointFqcns.distinct().sorted()) {
            val spec = inspectBaseEntryPoint(fqcn, classpath)
            for (tier in spec.tiers) {
                baseEntryPointsByTier.computeIfAbsent(tier) { mutableListOf() }.add(spec)
            }
        }

        return FeatureBridgeModel(
            packageName = packageName,
            bridgeName = bridgeName,
            contributorInterface = classpath.resolveClassNameByFqcn(contributorInterfaceFqcn),
            contextClass = classpath.resolveClassNameByFqcn(contextClassFqcn),
            viewModelContextClass = classpath.resolveClassNameByFqcn(viewModelContextClassFqcn),
            modulesByTier = modulesByTier.mapValues { (_, s) -> s.sortedBy { it.canonicalName() } },
            injectorsByTier = injectorsByTier.mapValues { (_, list) ->
                list.distinctBy { it.injectorClassName.canonicalName() }.sortedWith(
                    compareByDescending<FeatureBridgeModel.InjectorSpec> { it.superclassDepth }
                        .thenBy { it.targetClassName.canonicalName() },
                )
            },
            entryPointsByTier = entryPointsByTier.mapValues { (_, s) ->
                s.sortedBy { it.canonicalName() }
            },
            baseEntryPointsByTier = baseEntryPointsByTier.mapValues { (_, list) ->
                list.sortedBy { it.className.canonicalName() }
            },
            hasViewModels = hasViewModels,
        )
    }

    private fun isViewModelKeyModule(moduleFqcn: String): Boolean =
        moduleFqcn.endsWith("_HiltModules.KeyModule") ||
            moduleFqcn.endsWith("_HiltModules\$KeyModule")

    private fun readClassNode(internalName: String, classpath: ClasspathIndex): ClassNode {
        val bytes = requireNotNull(classpath.findBytes(internalName)) {
            "Unable to read bytecode for $internalName"
        }
        return ClassNode(Opcodes.ASM9).also { node ->
            ClassReader(bytes).accept(
                node,
                ClassReader.SKIP_CODE or ClassReader.SKIP_DEBUG or ClassReader.SKIP_FRAMES,
            )
        }
    }

    private fun inspectGeneratedInjector(
        injectorFqcn: String,
        tier: HiltTier,
        classpath: ClasspathIndex,
    ): FeatureBridgeModel.InjectorSpec {
        val internalName = requireNotNull(classpath.findInternalNameByFqcn(injectorFqcn)) {
            "Generated injector class not found on classpath: $injectorFqcn"
        }
        val methods = readClassNode(internalName, classpath).methods.filter { m ->
            (m.access and Opcodes.ACC_ABSTRACT) != 0 &&
                (m.access and (Opcodes.ACC_SYNTHETIC or Opcodes.ACC_BRIDGE)) == 0 &&
                Type.getArgumentTypes(m.desc).size == 1 &&
                Type.getReturnType(m.desc) == Type.VOID_TYPE
        }
        check(methods.size == 1) {
            "Expected single injector method on $injectorFqcn, found ${methods.map { it.name }}"
        }
        val method = methods.single()
        val targetInternal = Type.getArgumentTypes(method.desc)[0].internalName
        return FeatureBridgeModel.InjectorSpec(
            tier = tier,
            injectorClassName = classpath.resolveClassName(internalName),
            methodName = method.name,
            targetClassName = classpath.resolveClassName(targetInternal),
            superclassDepth = classpath.superclassDepth(targetInternal),
        )
    }

    private fun inspectBaseEntryPoint(
        fqcn: String,
        classpath: ClasspathIndex,
    ): FeatureBridgeModel.BaseEntryPointSpec {
        val internalName = requireNotNull(classpath.findInternalNameByFqcn(fqcn)) {
            "Base @EntryPoint class not found on classpath: $fqcn"
        }
        val rootNode = readClassNode(internalName, classpath)
        check((rootNode.access and Opcodes.ACC_INTERFACE) != 0) {
            "Base entry point $fqcn must be an interface"
        }
        val anns = allAnnotations(rootNode.visibleAnnotations, rootNode.invisibleAnnotations)
        check(anns.any { it.desc == ENTRY_POINT_DESC }) {
            "Base entry point $fqcn is missing @dagger.hilt.EntryPoint"
        }
        val installIn = anns.firstOrNull { it.desc == INSTALL_IN_DESC }
        val componentTypes = extractInstallInTypes(installIn)
        check(componentTypes.isNotEmpty()) {
            "Base entry point $fqcn is missing @dagger.hilt.InstallIn"
        }
        val tiers = componentTypes.map { compFqcn ->
            requireNotNull(HiltTier.fromComponentFqcn(compFqcn)) {
                "Unsupported @InstallIn component '$compFqcn' on base entry point $fqcn"
            }
        }.distinct()

        return FeatureBridgeModel.BaseEntryPointSpec(
            className = classpath.resolveClassName(internalName),
            tiers = tiers,
            methods = collectEntryPointMethods(internalName, fqcn, classpath),
        )
    }

    private fun collectEntryPointMethods(
        rootInternalName: String,
        rootFqcn: String,
        classpath: ClasspathIndex,
    ): List<FeatureBridgeModel.EntryPointMethodSpec> {
        val queue = ArrayDeque(listOf(rootInternalName))
        val visited = HashSet<String>()
        val methodsBySignature = LinkedHashMap<String, FeatureBridgeModel.EntryPointMethodSpec>()

        while (queue.isNotEmpty()) {
            val current = queue.removeFirst()
            if (!visited.add(current) || classpath.findBytes(current) == null) continue
            val node = readClassNode(current, classpath)
            node.interfaces.forEach(queue::add)
            for (method in node.methods) {
                if ((method.access and Opcodes.ACC_ABSTRACT) == 0 ||
                    (method.access and Opcodes.ACC_STATIC) != 0 ||
                    (method.access and (Opcodes.ACC_SYNTHETIC or Opcodes.ACC_BRIDGE)) != 0
                ) {
                    continue
                }
                require(Type.getArgumentTypes(method.desc).isEmpty()) {
                    "Base @EntryPoint $rootFqcn method '${method.name}${method.desc}' must take " +
                        "0 parameters"
                }
                val returnType = JvmSignatureParser.parseMethodReturnType(
                    method.desc,
                    method.signature,
                    classpath,
                )
                val qualifiers = allAnnotations(
                    method.visibleAnnotations,
                    method.invisibleAnnotations,
                ).filter { classpath.isQualifierAnnotation(it.desc) }
                    .map { JvmSignatureParser.toAnnotationSpec(it, classpath) }
                    .sortedBy { it.toString() }
                val key = FeatureBridgeModel.BindingKey(
                    qualifiers = qualifiers.mapTo(LinkedHashSet()) { it.toString() },
                    typeCanonical = returnType.toString(),
                )
                methodsBySignature.putIfAbsent(
                    "${method.name}:$returnType",
                    FeatureBridgeModel.EntryPointMethodSpec(
                        name = method.name,
                        returnType = returnType,
                        qualifiers = qualifiers,
                        bindingKey = key,
                    ),
                )
            }
        }
        return methodsBySignature.values.sortedBy { it.name }
    }

    private fun allAnnotations(
        visible: List<AnnotationNode>?,
        invisible: List<AnnotationNode>?,
    ): List<AnnotationNode> = visible.orEmpty() + invisible.orEmpty()

    private fun extractInstallInTypes(ann: AnnotationNode?): List<String> {
        val raw = ann?.values ?: return emptyList()
        for (i in 0 until raw.size step 2) {
            if (raw[i] == "value") {
                return (raw[i + 1] as? List<*>)
                    .orEmpty()
                    .filterIsInstance<Type>()
                    .map { it.className }
            }
        }
        return emptyList()
    }
}
