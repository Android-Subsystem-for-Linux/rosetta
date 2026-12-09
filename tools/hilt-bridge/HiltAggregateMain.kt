package buildtools.hilt

import com.squareup.javapoet.ClassName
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
import java.io.FileOutputStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import java.time.LocalDateTime
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream
import org.objectweb.asm.Opcodes
import org.slf4j.Logger
import org.slf4j.LoggerFactory

/**
 * Pure-JVM cross-module Hilt aggregator (zero Gradle runtime).
 * Scans transitive runtime JARs via ASM and emits ComponentTreeDeps, proxy, and root sentinel sources.
 */
object HiltAggregateMain {
    private val FIXED_ZIP_TIME: LocalDateTime = LocalDateTime.of(1980, 1, 1, 0, 0, 0)

    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val args = expandArgs(rawArgs)
        val inputJars = mutableListOf<File>()
        var outSrcJar: Path? = null
        var disableCrossCompilationRootValidation = false

        var i = 0
        while (i < args.size) {
            when (val flag = args[i]) {
                "--input-jar" -> inputJars.add(File(args[++i]))

                "--out-srcjar" -> outSrcJar = Path.of(args[++i])

                "--disable-cross-compilation-root-validation" ->
                    disableCrossCompilationRootValidation =
                        true

                else -> error("Unknown flag: $flag")
            }
            i++
        }
        val targetJar = requireNotNull(outSrcJar) { "Missing --out-srcjar" }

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
                val proxies = snapshot.allAggregatedDepProxies.associate { it.value to it.fqName }
                generateComponentTreeDeps(proxies, workDir.toFile(), trees)

                val remainingProxies =
                    snapshot.allAggregatedDepProxies - snapshot.aggregatedDepProxies
                generateElementProxies(workDir.toFile(), remainingProxies)

                generateProcessedRootSentinels(workDir.toFile(), rootsToProcess.map { it.root })
            }

            zipDeterministic(workDir, targetJar)
        } finally {
            workDir.toFile().deleteRecursively()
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

    // Hilt's Aggregator and source generators are declared `internal` in hilt-android-gradle-plugin
    // (public JVM bytecode, inaccessible to external Kotlin compilation units without reflection).
    @Suppress("UNCHECKED_CAST")
    private fun <T> readIrSet(target: Any, getterName: String): Set<T> =
        target.javaClass.getMethod(getterName).invoke(target) as Set<T>

    private fun scanAggregatedMetadata(logger: Logger, inputJars: List<File>): AggregatedSnapshot {
        val aggregatorClass = Class.forName("dagger.hilt.android.plugin.task.Aggregator")
        val companion = aggregatorClass.getField("Companion").get(null)
        val fromMethod = companion.javaClass.getMethod(
            "from",
            Logger::class.java,
            Int::class.javaPrimitiveType,
            Iterable::class.java,
        )
        val aggregator =
            requireNotNull(fromMethod.invoke(companion, logger, Opcodes.ASM9, inputJars))
        return AggregatedSnapshot(
            aggregatedRoots = readIrSet(aggregator, "getAggregatedRoots"),
            processedRoots = readIrSet(aggregator, "getProcessedRoots"),
            defineComponentDeps = readIrSet(aggregator, "getDefineComponentDeps"),
            aliasOfDeps = readIrSet(aggregator, "getAliasOfDeps"),
            aggregatedDeps = readIrSet(aggregator, "getAggregatedDeps"),
            aggregatedDepProxies = readIrSet(aggregator, "getAggregatedDepProxies"),
            allAggregatedDepProxies = readIrSet(aggregator, "getAllAggregatedDepProxies"),
            uninstallModulesDeps = readIrSet(aggregator, "getUninstallModulesDeps"),
            earlyEntryPointDeps = readIrSet(aggregator, "getEarlyEntryPointDeps"),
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

    private fun zipDeterministic(dir: Path, outZip: Path) {
        Files.createDirectories(outZip.toAbsolutePath().parent)
        val files = Files.walk(dir).use { stream ->
            stream.filter(Files::isRegularFile)
                .sorted(compareBy { dir.relativize(it).toString().replace('\\', '/') })
                .toList()
        }
        ZipOutputStream(BufferedOutputStream(FileOutputStream(outZip.toFile()))).use { zos ->
            for (f in files) {
                val rel = dir.relativize(f).toString().replace('\\', '/')
                zos.putNextEntry(ZipEntry(rel).apply { timeLocal = FIXED_ZIP_TIME })
                zos.write(Files.readAllBytes(f))
                zos.closeEntry()
            }
        }
    }
}
