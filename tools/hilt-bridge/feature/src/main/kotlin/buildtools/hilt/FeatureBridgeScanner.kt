package buildtools.hilt

import com.squareup.javapoet.ClassName
import com.squareup.javapoet.ParameterizedTypeName
import com.squareup.javapoet.TypeName
import com.squareup.javapoet.WildcardTypeName
import java.io.File
import java.util.zip.ZipFile
import org.objectweb.asm.ClassReader
import org.objectweb.asm.Opcodes
import org.objectweb.asm.Type
import org.objectweb.asm.tree.AnnotationNode
import org.objectweb.asm.tree.ClassNode

/**
 * Pure-ASM scanner for Split APK `hilt_aggregated_deps` metadata, `*_GeneratedInjector`
 * interfaces, `@HiltViewModel` `KeyModule` `@LazyClassKey` targets, and Base `@EntryPoint`
 * bridges (auto-discovered via `--bridge-annotation` and/or explicit `--base-entry-point`).
 */
object FeatureBridgeScanner {
    private const val AGGREGATED_DEPS_PREFIX = "hilt_aggregated_deps/"
    private const val AGGREGATED_DEPS_DESC =
        "Ldagger/hilt/processor/internal/aggregateddeps/AggregatedDeps;"
    private const val GENERATED_INJECTOR_SUFFIX = "_GeneratedInjector"
    private const val HILT_FRAMEWORK_PREFIX = "dagger.hilt."
    private const val ENTRY_POINT_DESC = "Ldagger/hilt/EntryPoint;"
    private const val INSTALL_IN_DESC = "Ldagger/hilt/InstallIn;"
    private const val LAZY_CLASS_KEY_DESC = "Ldagger/multibindings/LazyClassKey;"

    private val UNWRAPPABLE_FRAMEWORK_TYPES = setOf(
        "javax.inject.Provider",
        "jakarta.inject.Provider",
        "dagger.Lazy",
    )
    private val FORBIDDEN_FRAMEWORK_TYPES = setOf("dagger.MembersInjector")

    data class AggregatedDepRecord(
        val classInternalName: String,
        val components: List<String>,
        val test: String?,
        val replaces: List<String>,
        val modules: List<String>,
        val entryPoints: List<String>,
        val componentEntryPoints: List<String>,
    )

    fun readAggregatedDeps(jars: List<File>): List<AggregatedDepRecord> {
        val seenEntries = HashSet<String>()
        val records = mutableListOf<AggregatedDepRecord>()
        for (jar in jars) {
            if (!jar.isFile) continue
            ZipFile(jar).use { zip ->
                val entries = zip.entries()
                while (entries.hasMoreElements()) {
                    val entry = entries.nextElement()
                    val name = entry.name
                    if (entry.isDirectory ||
                        !name.startsWith(AGGREGATED_DEPS_PREFIX) ||
                        !name.endsWith(".class") ||
                        !seenEntries.add(name)
                    ) {
                        continue
                    }
                    val bytes = zip.getInputStream(entry).use { it.readBytes() }
                    parseAggregatedDepClass(name.removeSuffix(".class"), bytes)?.let(records::add)
                }
            }
        }
        return records
    }

    fun scan(
        inputJars: List<File>,
        baseJars: List<File>,
        classpath: ClasspathIndex,
        baseEntryPointFqcns: List<String>,
        bridgeAnnotationFqcns: List<String>,
        packageName: String,
        bridgeName: String,
        contributorInterfaceFqcn: String,
        contextClassFqcn: String,
        viewModelContextClassFqcn: String,
    ): FeatureBridgeModel {
        val prodDeps = readAggregatedDeps(inputJars).filter(::isProdUserDep)
        val baseDeps = if (baseJars.isNotEmpty()) {
            readAggregatedDeps(baseJars).filter(::isProdUserDep)
        } else {
            emptyList()
        }
        verifyNoBaseDepCollision(prodDeps, baseDeps)

        val discoveredBaseBridges = discoverAnnotatedBaseBridges(
            baseDeps = baseDeps,
            bridgeAnnotationFqcns = bridgeAnnotationFqcns,
            classpath = classpath,
        )
        val allBaseEntryPoints = (discoveredBaseBridges + baseEntryPointFqcns).distinct().sorted()
        val splitParts = collectSplitDeps(prodDeps, classpath)

        val baseEntryPointsByTier =
            linkedMapOf<HiltTier, MutableList<FeatureBridgeModel.BaseEntryPointSpec>>()
        for (fqcn in allBaseEntryPoints) {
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
            modulesByTier = splitParts.modulesByTier.mapValues { (_, s) ->
                s.sortedBy { it.canonicalName() }
            },
            injectorsByTier = splitParts.injectorsByTier.mapValues { (_, list) ->
                list.distinctBy { it.injectorClassName.canonicalName() }
                    .sortedBy { it.targetClassName.canonicalName() }
            },
            entryPointsByTier = splitParts.entryPointsByTier.mapValues { (_, s) ->
                s.sortedBy { it.canonicalName() }
            },
            baseEntryPointsByTier = baseEntryPointsByTier.mapValues { (_, list) ->
                list.sortedBy { it.className.canonicalName() }
            },
            viewModelClasses = splitParts.viewModelClasses.sortedBy { it.canonicalName() },
        )
    }

    private data class SplitDepsCollection(
        val modulesByTier: Map<HiltTier, Set<ClassName>>,
        val injectorsByTier: Map<HiltTier, List<FeatureBridgeModel.InjectorSpec>>,
        val entryPointsByTier: Map<HiltTier, Set<ClassName>>,
        val viewModelClasses: Set<ClassName>,
    )

    private fun collectSplitDeps(
        prodDeps: List<AggregatedDepRecord>,
        classpath: ClasspathIndex,
    ): SplitDepsCollection {
        val replacedModules = prodDeps.flatMapTo(HashSet()) { it.replaces }
        val modulesByTier = linkedMapOf<HiltTier, MutableSet<ClassName>>()
        val injectorsByTier = linkedMapOf<HiltTier, MutableList<FeatureBridgeModel.InjectorSpec>>()
        val entryPointsByTier = linkedMapOf<HiltTier, MutableSet<ClassName>>()
        val viewModelClasses = LinkedHashSet<ClassName>()

        for (dep in prodDeps) {
            val tiers = dep.components.map { compFqcn ->
                requireNotNull(HiltTier.fromComponentFqcn(compFqcn)) {
                    "Unsupported Hilt component '$compFqcn' in ${dep.classInternalName}"
                }
            }
            for (moduleFqcn in dep.modules) {
                if (moduleFqcn in replacedModules) continue
                val moduleClass = classpath.resolveClassNameByFqcn(moduleFqcn)
                for (tier in tiers) {
                    modulesByTier.computeIfAbsent(tier) { LinkedHashSet() }.add(moduleClass)
                }
                if (isViewModelKeyModule(moduleFqcn)) {
                    viewModelClasses += extractViewModelClass(moduleFqcn, classpath)
                }
            }
            for (entryPointFqcn in dep.entryPoints) {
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
        return SplitDepsCollection(
            modulesByTier = modulesByTier,
            injectorsByTier = injectorsByTier,
            entryPointsByTier = entryPointsByTier,
            viewModelClasses = viewModelClasses,
        )
    }

    private fun verifyNoBaseDepCollision(
        featureDeps: List<AggregatedDepRecord>,
        baseDeps: List<AggregatedDepRecord>,
    ) {
        if (baseDeps.isEmpty()) return
        val baseStubs = baseDeps.mapTo(HashSet()) { it.classInternalName }
        val collisions = featureDeps
            .map { it.classInternalName }
            .filter { it in baseStubs }
            .distinct()
            .sorted()
        check(collisions.isEmpty()) {
            "Split input JARs duplicate base hilt_aggregated_deps stub(s): $collisions"
        }
    }

    private fun discoverAnnotatedBaseBridges(
        baseDeps: List<AggregatedDepRecord>,
        bridgeAnnotationFqcns: List<String>,
        classpath: ClasspathIndex,
    ): List<String> {
        if (bridgeAnnotationFqcns.isEmpty() || baseDeps.isEmpty()) return emptyList()
        val bridgeDescs = bridgeAnnotationFqcns
            .mapTo(HashSet()) { "L${it.replace('.', '/')};" }
        val discovered = LinkedHashSet<String>()
        for (dep in baseDeps) {
            for (epFqcn in dep.entryPoints) {
                if (epFqcn.endsWith(GENERATED_INJECTOR_SUFFIX)) continue
                val internalName = classpath.findInternalNameByFqcn(epFqcn) ?: continue
                val node = readClassNode(internalName, classpath)
                val anns = allAnnotations(node.visibleAnnotations, node.invisibleAnnotations)
                if (anns.any { it.desc in bridgeDescs }) {
                    discovered += epFqcn
                }
            }
        }
        return discovered.sorted()
    }

    private fun parseAggregatedDepClass(
        classInternalName: String,
        bytes: ByteArray,
    ): AggregatedDepRecord? {
        val node = ClassNode(Opcodes.ASM9).also {
            ClassReader(bytes).accept(
                it,
                ClassReader.SKIP_CODE or ClassReader.SKIP_DEBUG or ClassReader.SKIP_FRAMES,
            )
        }
        val ann = allAnnotations(node.visibleAnnotations, node.invisibleAnnotations)
            .firstOrNull { it.desc == AGGREGATED_DEPS_DESC }
            ?: return null
        val values = annotationValuesMap(ann)
        val rawTest = values["test"] as? String
        return AggregatedDepRecord(
            classInternalName = classInternalName,
            components = stringListValue(values["components"]),
            test = rawTest?.takeIf { it.isNotEmpty() },
            replaces = stringListValue(values["replaces"]),
            modules = stringListValue(values["modules"]),
            entryPoints = stringListValue(values["entryPoints"]),
            componentEntryPoints = stringListValue(values["componentEntryPoints"]),
        )
    }

    private fun isProdUserDep(dep: AggregatedDepRecord): Boolean = dep.test == null &&
        dep.modules.none { it.startsWith(HILT_FRAMEWORK_PREFIX) } &&
        dep.entryPoints.none { it.startsWith(HILT_FRAMEWORK_PREFIX) } &&
        dep.componentEntryPoints.none { it.startsWith(HILT_FRAMEWORK_PREFIX) }

    private fun isViewModelKeyModule(moduleFqcn: String): Boolean =
        moduleFqcn.endsWith("_HiltModules.KeyModule") ||
            moduleFqcn.endsWith("_HiltModules\$KeyModule")

    private fun extractViewModelClass(moduleFqcn: String, classpath: ClasspathIndex): ClassName {
        val internalName = requireNotNull(classpath.findInternalNameByFqcn(moduleFqcn)) {
            "ViewModel KeyModule not found on classpath: $moduleFqcn"
        }
        val node = readClassNode(internalName, classpath)
        for (method in node.methods) {
            val lazyKey = allAnnotations(method.visibleAnnotations, method.invisibleAnnotations)
                .firstOrNull { it.desc == LAZY_CLASS_KEY_DESC }
                ?: continue
            val vmType = annotationValuesMap(lazyKey)["value"] as? Type
            if (vmType != null && vmType.sort == Type.OBJECT) {
                return classpath.resolveClassName(vmType.internalName)
            }
        }
        error("ViewModel KeyModule $moduleFqcn is missing @dagger.multibindings.LazyClassKey")
    }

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
            val tier = requireNotNull(HiltTier.fromComponentFqcn(compFqcn)) {
                "Unsupported @InstallIn component '$compFqcn' on base entry point $fqcn"
            }
            require(tier != HiltTier.VIEW_MODEL) {
                "Base @EntryPoint $fqcn cannot be installed in ViewModelComponent " +
                    "(no base ViewModelComponent instance exists across Split boundaries)"
            }
            tier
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
        val queue = ArrayDeque<Pair<String, Map<String, TypeName>>>()
        queue.add(rootInternalName to emptyMap())
        val visited = HashSet<String>()
        val methodsByName = LinkedHashMap<String, FeatureBridgeModel.EntryPointMethodSpec>()

        while (queue.isNotEmpty()) {
            val (current, typeEnv) = queue.removeFirst()
            if (!visited.add(current) || classpath.findBytes(current) == null) continue
            val node = readClassNode(current, classpath)
            enqueueSuperInterfaces(node, typeEnv, classpath, queue)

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
                // BFS visits subinterfaces before superinterfaces, so keeping the first entry per
                // 0-arg method name preserves covariant overrides without duplicate @Provides.
                if (method.name in methodsByName) continue

                val returnType = JvmSignatureParser.parseMethodReturnType(
                    descriptor = method.desc,
                    signature = method.signature,
                    classpath = classpath,
                    typeEnv = typeEnv,
                )
                val (providedType, unwrapKind) = unwrapFrameworkType(
                    returnType = returnType,
                    rootFqcn = rootFqcn,
                    methodName = method.name,
                )
                val qualifiers = allAnnotations(
                    method.visibleAnnotations,
                    method.invisibleAnnotations,
                ).filter { classpath.isQualifierAnnotation(it.desc) }
                    .map { JvmSignatureParser.toAnnotationSpec(it, classpath) }
                    .sortedBy { it.toString() }
                val key = FeatureBridgeModel.BindingKey(
                    qualifiers = qualifiers.mapTo(LinkedHashSet()) { it.toString() },
                    typeCanonical = providedType.toString(),
                )
                methodsByName[method.name] = FeatureBridgeModel.EntryPointMethodSpec(
                    name = method.name,
                    returnType = returnType,
                    providedType = providedType,
                    unwrapKind = unwrapKind,
                    qualifiers = qualifiers,
                    bindingKey = key,
                )
            }
        }
        return methodsByName.values.sortedBy { it.name }
    }

    private fun enqueueSuperInterfaces(
        node: ClassNode,
        typeEnv: Map<String, TypeName>,
        classpath: ClasspathIndex,
        queue: ArrayDeque<Pair<String, Map<String, TypeName>>>,
    ) {
        val superArgs = JvmSignatureParser.parseSuperInterfaceTypeArguments(
            classSignature = node.signature,
            classpath = classpath,
            typeEnv = typeEnv,
        )
        for (iface in node.interfaces) {
            val childEnv = buildChildTypeEnv(iface, superArgs[iface].orEmpty(), classpath)
            queue.add(iface to childEnv)
        }
    }

    private fun buildChildTypeEnv(
        ifaceInternalName: String,
        typeArgs: List<TypeName>,
        classpath: ClasspathIndex,
    ): Map<String, TypeName> {
        if (typeArgs.isEmpty() || classpath.findBytes(ifaceInternalName) == null) return emptyMap()
        val ifaceNode = readClassNode(ifaceInternalName, classpath)
        val formalParams = JvmSignatureParser.parseFormalTypeParameters(ifaceNode.signature)
        if (formalParams.isEmpty()) return emptyMap()
        check(formalParams.size == typeArgs.size) {
            "Type argument arity mismatch for $ifaceInternalName: " +
                "expected ${formalParams.size} ($formalParams), got ${typeArgs.size}"
        }
        return formalParams.zip(typeArgs).toMap()
    }

    private fun unwrapFrameworkType(
        returnType: TypeName,
        rootFqcn: String,
        methodName: String,
    ): Pair<TypeName, FeatureBridgeModel.UnwrapKind> {
        val rawCanonical = when (returnType) {
            is ParameterizedTypeName -> returnType.rawType.canonicalName()
            is ClassName -> returnType.canonicalName()
            else -> return returnType to FeatureBridgeModel.UnwrapKind.NONE
        }
        require(rawCanonical !in FORBIDDEN_FRAMEWORK_TYPES) {
            "Base @EntryPoint $rootFqcn method '$methodName' returns unsupported Dagger " +
                "framework type '$rawCanonical'"
        }
        if (rawCanonical !in UNWRAPPABLE_FRAMEWORK_TYPES) {
            return returnType to FeatureBridgeModel.UnwrapKind.NONE
        }
        require(returnType is ParameterizedTypeName && returnType.typeArguments.size == 1) {
            "Base @EntryPoint $rootFqcn method '$methodName' must parameterize '$rawCanonical'"
        }
        val rawInner = returnType.typeArguments.single()
        val inner = when (rawInner) {
            is WildcardTypeName -> {
                require(rawInner.lowerBounds.isEmpty() && rawInner.upperBounds.size == 1) {
                    "Base @EntryPoint $rootFqcn method '$methodName' has unsupported wildcard " +
                        "argument '$rawInner' in '$returnType'"
                }
                rawInner.upperBounds.single()
            }

            else -> rawInner
        }
        val innerRaw = when (inner) {
            is ParameterizedTypeName -> inner.rawType.canonicalName()
            is ClassName -> inner.canonicalName()
            else -> null
        }
        require(
            innerRaw !in UNWRAPPABLE_FRAMEWORK_TYPES &&
                innerRaw !in FORBIDDEN_FRAMEWORK_TYPES,
        ) {
            "Base @EntryPoint $rootFqcn method '$methodName' cannot nest Dagger framework " +
                "type '$returnType'"
        }
        return inner to FeatureBridgeModel.UnwrapKind.PROVIDER_OR_LAZY
    }

    private fun allAnnotations(
        visible: List<AnnotationNode>?,
        invisible: List<AnnotationNode>?,
    ): List<AnnotationNode> = visible.orEmpty() + invisible.orEmpty()

    private fun annotationValuesMap(ann: AnnotationNode): Map<String, Any?> {
        val raw = ann.values ?: return emptyMap()
        val map = LinkedHashMap<String, Any?>()
        for (i in 0 until raw.size step 2) {
            map[raw[i] as String] = raw[i + 1]
        }
        return map
    }

    private fun stringListValue(raw: Any?): List<String> = when (raw) {
        is List<*> -> raw.filterIsInstance<String>()
        is String -> listOf(raw)
        else -> emptyList()
    }

    private fun extractInstallInTypes(ann: AnnotationNode?): List<String> {
        val raw = ann?.let(::annotationValuesMap)?.get("value") ?: return emptyList()
        return (raw as? List<*>)
            .orEmpty()
            .filterIsInstance<Type>()
            .map { it.className }
    }
}
