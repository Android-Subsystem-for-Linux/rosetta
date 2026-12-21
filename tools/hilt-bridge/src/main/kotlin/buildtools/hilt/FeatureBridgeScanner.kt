package buildtools.hilt

import com.squareup.javapoet.ClassName
import dagger.hilt.processor.internal.root.ir.AggregatedDepsIr
import java.io.File
import org.objectweb.asm.AnnotationVisitor
import org.objectweb.asm.ClassReader
import org.objectweb.asm.ClassVisitor
import org.objectweb.asm.MethodVisitor
import org.objectweb.asm.Opcodes
import org.objectweb.asm.Type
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
        val rawDeps = scanAggregatedDeps(logger, inputJars)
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
            modulesByTier = modulesByTier.mapValues { (_, set) ->
                set.sortedBy { it.canonicalName() }
            },
            injectorsByTier = injectorsByTier.mapValues { (_, list) ->
                list.distinctBy { it.injectorClassName.canonicalName() }
                    .sortedWith(
                        compareByDescending<FeatureBridgeModel.InjectorSpec> { it.superclassDepth }
                            .thenBy { it.targetClassName.canonicalName() },
                    )
            },
            entryPointsByTier = entryPointsByTier.mapValues { (_, set) ->
                set.sortedBy { it.canonicalName() }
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

    // Hilt's Aggregator is declared `internal` in hilt-android-gradle-plugin (public JVM bytecode,
    // inaccessible to external Kotlin compilation units without reflection).
    @Suppress("UNCHECKED_CAST")
    private fun scanAggregatedDeps(logger: Logger, inputJars: List<File>): Set<AggregatedDepsIr> {
        val aggregatorClass = Class.forName("dagger.hilt.android.plugin.task.Aggregator")
        val companion = aggregatorClass.getField("Companion").get(null)
        val fromMethod = companion.javaClass.getMethod(
            "from",
            Logger::class.java,
            Int::class.javaPrimitiveType,
            Iterable::class.java,
        )
        val aggregator = requireNotNull(
            fromMethod.invoke(companion, logger, Opcodes.ASM9, inputJars),
        )
        return aggregatorClass.getMethod("getAggregatedDeps").invoke(aggregator)
            as Set<AggregatedDepsIr>
    }

    private fun inspectGeneratedInjector(
        injectorFqcn: String,
        tier: HiltTier,
        classpath: ClasspathIndex,
    ): FeatureBridgeModel.InjectorSpec {
        val internalName = requireNotNull(classpath.findInternalNameByFqcn(injectorFqcn)) {
            "Generated injector class not found on classpath: $injectorFqcn"
        }
        val bytes = requireNotNull(classpath.findBytes(internalName)) {
            "Unable to read bytecode for $injectorFqcn"
        }
        var methodName: String? = null
        var targetInternalName: String? = null
        ClassReader(bytes).accept(
            object : ClassVisitor(Opcodes.ASM9) {
                override fun visitMethod(
                    access: Int,
                    name: String,
                    descriptor: String,
                    signature: String?,
                    exceptions: Array<String>?,
                ): MethodVisitor? {
                    if ((access and Opcodes.ACC_ABSTRACT) == 0 ||
                        (access and (Opcodes.ACC_SYNTHETIC or Opcodes.ACC_BRIDGE)) != 0
                    ) {
                        return null
                    }
                    val argTypes = Type.getArgumentTypes(descriptor)
                    if (argTypes.size == 1 && Type.getReturnType(descriptor) == Type.VOID_TYPE) {
                        check(methodName == null) {
                            "Expected single injector method on $injectorFqcn, found $methodName and $name"
                        }
                        methodName = name
                        targetInternalName = argTypes[0].internalName
                    }
                    return null
                }
            },
            ClassReader.SKIP_CODE or ClassReader.SKIP_DEBUG or ClassReader.SKIP_FRAMES,
        )
        val resolvedMethod = requireNotNull(methodName) {
            "No inject method found on $injectorFqcn"
        }
        val resolvedTarget = requireNotNull(targetInternalName) {
            "No target type found on $injectorFqcn.$resolvedMethod"
        }
        return FeatureBridgeModel.InjectorSpec(
            tier = tier,
            injectorClassName = classpath.resolveClassName(internalName),
            methodName = resolvedMethod,
            targetClassName = classpath.resolveClassName(resolvedTarget),
            superclassDepth = classpath.superclassDepth(resolvedTarget),
        )
    }

    private fun inspectBaseEntryPoint(
        fqcn: String,
        classpath: ClasspathIndex,
    ): FeatureBridgeModel.BaseEntryPointSpec {
        val internalName = requireNotNull(classpath.findInternalNameByFqcn(fqcn)) {
            "Base @EntryPoint class not found on classpath: $fqcn"
        }
        val rootBytes = requireNotNull(classpath.findBytes(internalName)) {
            "Unable to read bytecode for base @EntryPoint $fqcn"
        }

        var isInterface = false
        var hasEntryPointAnnotation = false
        val installInComponents = mutableListOf<String>()
        ClassReader(rootBytes).accept(
            object : ClassVisitor(Opcodes.ASM9) {
                override fun visit(
                    version: Int,
                    access: Int,
                    name: String,
                    signature: String?,
                    superName: String?,
                    interfaces: Array<String>?,
                ) {
                    isInterface = (access and Opcodes.ACC_INTERFACE) != 0
                }

                override fun visitAnnotation(
                    descriptor: String,
                    visible: Boolean,
                ): AnnotationVisitor? {
                    if (descriptor == ENTRY_POINT_DESC) {
                        hasEntryPointAnnotation = true
                        return null
                    }
                    if (descriptor == INSTALL_IN_DESC) {
                        return object : AnnotationVisitor(Opcodes.ASM9) {
                            override fun visitArray(name: String): AnnotationVisitor? {
                                if (name != "value") return null
                                return object : AnnotationVisitor(Opcodes.ASM9) {
                                    override fun visit(elemName: String?, value: Any?) {
                                        if (value is Type) {
                                            installInComponents += value.className
                                        }
                                    }
                                }
                            }
                        }
                    }
                    return null
                }
            },
            ClassReader.SKIP_CODE or ClassReader.SKIP_DEBUG or ClassReader.SKIP_FRAMES,
        )

        check(isInterface) { "Base entry point $fqcn must be an interface" }
        check(hasEntryPointAnnotation) {
            "Base entry point $fqcn is missing @dagger.hilt.EntryPoint"
        }
        check(installInComponents.isNotEmpty()) {
            "Base entry point $fqcn is missing @dagger.hilt.InstallIn"
        }
        val tiers = installInComponents.map { compFqcn ->
            requireNotNull(HiltTier.fromComponentFqcn(compFqcn)) {
                "Unsupported @InstallIn component '$compFqcn' on base entry point $fqcn"
            }
        }.distinct()

        val methods = collectEntryPointMethods(internalName, fqcn, classpath)
        return FeatureBridgeModel.BaseEntryPointSpec(
            className = classpath.resolveClassName(internalName),
            tiers = tiers,
            methods = methods,
        )
    }

    private fun collectEntryPointMethods(
        rootInternalName: String,
        rootFqcn: String,
        classpath: ClasspathIndex,
    ): List<FeatureBridgeModel.EntryPointMethodSpec> {
        val queue = ArrayDeque<String>()
        val visited = HashSet<String>()
        val methodsBySignature = LinkedHashMap<String, FeatureBridgeModel.EntryPointMethodSpec>()
        queue.add(rootInternalName)

        while (queue.isNotEmpty()) {
            val current = queue.removeFirst()
            if (!visited.add(current)) continue
            val bytes = classpath.findBytes(current) ?: continue
            ClassReader(bytes).accept(
                object : ClassVisitor(Opcodes.ASM9) {
                    override fun visit(
                        version: Int,
                        access: Int,
                        name: String,
                        signature: String?,
                        superName: String?,
                        interfaces: Array<String>?,
                    ) {
                        interfaces?.forEach { queue.add(it) }
                    }

                    override fun visitMethod(
                        access: Int,
                        name: String,
                        descriptor: String,
                        signature: String?,
                        exceptions: Array<String>?,
                    ): MethodVisitor? {
                        if ((access and Opcodes.ACC_ABSTRACT) == 0 ||
                            (access and Opcodes.ACC_STATIC) != 0 ||
                            (access and (Opcodes.ACC_SYNTHETIC or Opcodes.ACC_BRIDGE)) != 0
                        ) {
                            return null
                        }
                        require(Type.getArgumentTypes(descriptor).isEmpty()) {
                            "Base @EntryPoint $rootFqcn method '$name$descriptor' must take 0 " +
                                "parameters"
                        }
                        val returnType = JvmSignatureParser.parseMethodReturnType(
                            descriptor,
                            signature,
                            classpath,
                        )
                        val qualifiers = mutableListOf<JvmSignatureParser.AnnotationData>()
                        return object : MethodVisitor(Opcodes.ASM9) {
                            override fun visitAnnotation(
                                annDesc: String,
                                visible: Boolean,
                            ): AnnotationVisitor? {
                                if (!classpath.isQualifierAnnotation(annDesc)) return null
                                return JvmSignatureParser.collectAnnotation(annDesc) { data ->
                                    qualifiers += data
                                }
                            }

                            override fun visitEnd() {
                                val sortedQualifiers = qualifiers.sortedBy {
                                    it.canonicalKey(classpath)
                                }
                                val key = FeatureBridgeModel.BindingKey(
                                    qualifiers = sortedQualifiers.mapTo(LinkedHashSet()) {
                                        it.canonicalKey(classpath)
                                    },
                                    typeCanonical = returnType.toString(),
                                )
                                methodsBySignature.putIfAbsent(
                                    "$name:$returnType",
                                    FeatureBridgeModel.EntryPointMethodSpec(
                                        name = name,
                                        returnType = returnType,
                                        qualifiers = sortedQualifiers,
                                        bindingKey = key,
                                    ),
                                )
                            }
                        }
                    }
                },
                ClassReader.SKIP_CODE or ClassReader.SKIP_DEBUG or ClassReader.SKIP_FRAMES,
            )
        }
        return methodsBySignature.values.sortedBy { it.name }
    }
}
