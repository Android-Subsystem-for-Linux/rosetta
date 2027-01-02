package buildtools.hilt

import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
import com.squareup.javapoet.AnnotationSpec
import com.squareup.javapoet.ClassName
import com.squareup.javapoet.JavaFile
import com.squareup.javapoet.MethodSpec
import com.squareup.javapoet.TypeSpec
import dagger.hilt.processor.internal.root.ir.AggregatedDepsIr
import dagger.hilt.processor.internal.root.ir.AggregatedEarlyEntryPointIr
import dagger.hilt.processor.internal.root.ir.AggregatedElementProxyIr
import dagger.hilt.processor.internal.root.ir.AggregatedRootIr
import dagger.hilt.processor.internal.root.ir.AggregatedRootIrValidator
import dagger.hilt.processor.internal.root.ir.AggregatedUninstallModulesIr
import dagger.hilt.processor.internal.root.ir.AliasOfPropagatedDataIr
import dagger.hilt.processor.internal.root.ir.ComponentTreeDepsIr
import dagger.hilt.processor.internal.root.ir.ComponentTreeDepsIrCreator
import dagger.hilt.processor.internal.root.ir.DefineComponentClassesIr
import dagger.hilt.processor.internal.root.ir.ProcessedRootSentinelIr
import java.io.BufferedOutputStream
import java.io.File
import java.nio.file.Files
import java.nio.file.Path
import java.util.zip.Deflater
import java.util.zip.ZipEntry
import java.util.zip.ZipFile
import java.util.zip.ZipOutputStream
import javax.lang.model.element.Modifier
import org.objectweb.asm.Opcodes
import org.slf4j.Logger
import org.slf4j.LoggerFactory

/**
 * Pure-JVM cross-module Hilt aggregator (zero Gradle runtime).
 * Scans transitive runtime JARs via Hilt's ASM `Aggregator`, emits per-tree `@Binds
 * ActivityRetainedComponent` bridge modules (so child components access `ActivityRetainedComponent`
 * with zero reflection), and emits ComponentTreeDeps, proxy, and root sentinel sources.
 */
object HiltAggregateMain {
    private const val COMPONENT_TREE_DEPS_SUFFIX = "_ComponentTreeDeps"
    private const val AGGREGATED_DEPS_PACKAGE = "hilt_aggregated_deps"
    private const val ACTIVITY_RETAINED_FQCN =
        "dagger.hilt.android.components.ActivityRetainedComponent"

    private val DAGGER_MODULE = ClassName.get("dagger", "Module")
    private val DAGGER_BINDS = ClassName.get("dagger", "Binds")
    private val DISABLE_INSTALL_IN_CHECK =
        ClassName.get("dagger.hilt.migration", "DisableInstallInCheck")
    private val AGGREGATED_DEPS_ANN =
        ClassName.get("dagger.hilt.processor.internal.aggregateddeps", "AggregatedDeps")
    private val ACTIVITY_RETAINED_COMPONENT =
        ClassName.get("dagger.hilt.android.components", "ActivityRetainedComponent")
    private val ACTIVITY_RETAINED_DEFINE_DEP = ClassName.get(
        "dagger.hilt.processor.internal.definecomponent.codegen",
        "_dagger_hilt_android_components_ActivityRetainedComponent",
    )

    private val hiltAggregatedPackages: Set<String> by lazy {
        val cls = Class.forName("dagger.hilt.android.plugin.root.AggregatedAnnotation")
        val companion = cls.getField("Companion").get(null)

        @Suppress("UNCHECKED_CAST")
        val packages = companion.javaClass.getMethod("getAGGREGATED_PACKAGES").invoke(companion)
            as List<String>
        packages.toSet()
    }

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val parser = ArgParser.parse(
            rawArgs,
            switches = setOf("--disable-cross-compilation-root-validation"),
        )
        val inputJars = parser.files("--input-jar")
        val targetJar = parser.requirePath("--out-srcjar")
        val disableCrossCompilationRootValidation =
            parser.hasSwitch("--disable-cross-compilation-root-validation")
        parser.requireAllConsumed()

        val workDir = Files.createTempDirectory("hilt-aggregate-")
        try {
            val logger = LoggerFactory.getLogger(HiltAggregateMain::class.java)
            val snapshot = scanAggregatedMetadata(logger, inputJars)
            val rootsToProcess = AggregatedRootIrValidator.rootsToProcess(
                isCrossCompilationRootValidationDisabled = disableCrossCompilationRootValidation,
                processedRootSentinels = snapshot.processedRoots,
                aggregatedRoots = snapshot.aggregatedRoots,
            )

            if (rootsToProcess.isNotEmpty()) {
                val trees = ComponentTreeDepsIrCreator.components(
                    isSharedTestComponentsEnabled = true,
                    aggregatedRoots = rootsToProcess,
                    defineComponentDeps = snapshot.defineComponentDeps,
                    aliasOfDeps = snapshot.aliasOfDeps,
                    aggregatedDeps = snapshot.aggregatedDeps,
                    aggregatedUninstallModulesDeps = snapshot.uninstallModulesDeps,
                    aggregatedEarlyEntryPointDeps = snapshot.earlyEntryPointDeps,
                )
                val enrichedTrees = trees.mapTo(LinkedHashSet()) { tree ->
                    injectActivityRetainedComponentModule(tree, workDir)
                }
                val proxies = snapshot.allAggregatedDepProxies.associate { it.value to it.fqName }
                generateComponentTreeDeps(proxies, workDir.toFile(), enrichedTrees)

                val remainingProxies =
                    snapshot.allAggregatedDepProxies - snapshot.aggregatedDepProxies
                generateElementProxies(workDir.toFile(), remainingProxies)

                generateProcessedRootSentinels(workDir.toFile(), rootsToProcess.map { it.root })
            }

            BridgeSupport.zipDeterministic(workDir, targetJar)
        } finally {
            workDir.toFile().deleteRecursively()
        }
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

    @Suppress("UNCHECKED_CAST")
    fun <T> readAggregatorSet(aggregator: Any, getterName: String): Set<T> =
        aggregator.javaClass.getMethod(getterName).invoke(aggregator) as Set<T>

    fun injectActivityRetainedComponentModule(
        tree: ComponentTreeDepsIr,
        workDir: Path,
    ): ComponentTreeDepsIr {
        if (ACTIVITY_RETAINED_DEFINE_DEP !in tree.defineComponentDeps) return tree

        val simpleName = tree.name.simpleName()
        check(simpleName.endsWith(COMPONENT_TREE_DEPS_SUFFIX)) {
            "Unexpected ComponentTreeDeps class name: ${tree.name}"
        }
        val prefix = simpleName.removeSuffix(COMPONENT_TREE_DEPS_SUFFIX)
        val pkg = tree.name.packageName()
        val retainedSubcomponent =
            ClassName.get(pkg, "${prefix}_HiltComponents").nestedClass("ActivityRetainedC")
        val moduleClass = ClassName.get(pkg, "${prefix}_ActivityRetainedComponentModule")
        val depSimpleName = "_" +
            (if (pkg.isEmpty()) "" else "${pkg.replace('.', '_')}_") +
            moduleClass.simpleName()
        val depClass = ClassName.get(AGGREGATED_DEPS_PACKAGE, depSimpleName)

        val moduleType = TypeSpec.interfaceBuilder(moduleClass)
            .addModifiers(Modifier.PUBLIC)
            .addAnnotation(DAGGER_MODULE)
            .addAnnotation(DISABLE_INSTALL_IN_CHECK)
            .addMethod(
                MethodSpec.methodBuilder("bindActivityRetainedComponent")
                    .addModifiers(Modifier.PUBLIC, Modifier.ABSTRACT)
                    .addAnnotation(DAGGER_BINDS)
                    .addParameter(retainedSubcomponent, "component")
                    .returns(ACTIVITY_RETAINED_COMPONENT)
                    .build(),
            )
            .build()
        JavaFile.builder(pkg, moduleType).build().writeTo(workDir)

        val depAnn = AnnotationSpec.builder(AGGREGATED_DEPS_ANN)
            .addMember("components", "\$S", ACTIVITY_RETAINED_FQCN)
            .addMember("modules", "\$S", moduleClass.canonicalName())
            .build()
        val depType = TypeSpec.classBuilder(depClass)
            .addModifiers(Modifier.PUBLIC, Modifier.FINAL)
            .addAnnotation(depAnn)
            .build()
        JavaFile.builder(AGGREGATED_DEPS_PACKAGE, depType).build().writeTo(workDir)

        return tree.copy(aggregatedDeps = tree.aggregatedDeps + depClass)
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

    private data class AggregatedSnapshot(
        val aggregatedRoots: Set<AggregatedRootIr>,
        val processedRoots: Set<ProcessedRootSentinelIr>,
        val defineComponentDeps: Set<DefineComponentClassesIr>,
        val aliasOfDeps: Set<AliasOfPropagatedDataIr>,
        val aggregatedDeps: Set<AggregatedDepsIr>,
        val aggregatedDepProxies: Set<AggregatedElementProxyIr>,
        val allAggregatedDepProxies: Set<AggregatedElementProxyIr>,
        val uninstallModulesDeps: Set<AggregatedUninstallModulesIr>,
        val earlyEntryPointDeps: Set<AggregatedEarlyEntryPointIr>,
    )

    private fun scanAggregatedMetadata(logger: Logger, inputJars: List<File>): AggregatedSnapshot {
        val aggregator = invokeHiltAggregator(logger, inputJars)
        return AggregatedSnapshot(
            aggregatedRoots = readAggregatorSet(aggregator, "getAggregatedRoots"),
            processedRoots = readAggregatorSet(aggregator, "getProcessedRoots"),
            defineComponentDeps = readAggregatorSet(aggregator, "getDefineComponentDeps"),
            aliasOfDeps = readAggregatorSet(aggregator, "getAliasOfDeps"),
            aggregatedDeps = readAggregatorSet(aggregator, "getAggregatedDeps"),
            aggregatedDepProxies = readAggregatorSet(aggregator, "getAggregatedDepProxies"),
            allAggregatedDepProxies = readAggregatorSet(aggregator, "getAllAggregatedDepProxies"),
            uninstallModulesDeps = readAggregatorSet(aggregator, "getUninstallModulesDeps"),
            earlyEntryPointDeps = readAggregatorSet(aggregator, "getEarlyEntryPointDeps"),
        )
    }

    private fun generateComponentTreeDeps(
        proxies: Map<ClassName, ClassName>,
        outDir: File,
        trees: Set<ComponentTreeDepsIr>,
    ) {
        val cls = Class.forName("dagger.hilt.android.plugin.root.ComponentTreeDepsGenerator")
        val gen = cls.getConstructor(Map::class.java, File::class.java).newInstance(proxies, outDir)
        val method = cls.getMethod("generate", ComponentTreeDepsIr::class.java)
        for (tree in trees) {
            method.invoke(gen, tree)
        }
    }

    private fun generateElementProxies(outDir: File, proxies: Set<AggregatedElementProxyIr>) {
        val cls = Class.forName("dagger.hilt.android.plugin.root.AggregatedElementProxyGenerator")
        val gen = cls.getConstructor(File::class.java).newInstance(outDir)
        val method = cls.getMethod("generate", AggregatedElementProxyIr::class.java)
        for (proxy in proxies) {
            method.invoke(gen, proxy)
        }
    }

    private fun generateProcessedRootSentinels(outDir: File, roots: List<ClassName>) {
        val cls = Class.forName("dagger.hilt.android.plugin.root.ProcessedRootSentinelGenerator")
        val gen = cls.getConstructor(File::class.java).newInstance(outDir)
        val method = cls.getMethod("generate", ClassName::class.java)
        for (root in roots) {
            method.invoke(gen, root)
        }
    }
}
