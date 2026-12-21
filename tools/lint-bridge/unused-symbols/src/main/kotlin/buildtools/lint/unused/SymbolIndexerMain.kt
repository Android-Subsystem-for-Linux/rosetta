package buildtools.lint.unused

import buildtools.common.ArgParser
import com.intellij.openapi.util.Disposer
import dev.detekt.core.parser.createCompilerConfiguration
import java.io.OutputStream
import java.io.PrintStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import kotlin.io.path.Path as toPath
import kotlin.system.exitProcess
import org.jetbrains.kotlin.analysis.api.KaExperimentalApi
import org.jetbrains.kotlin.analysis.api.KaImplementationDetail
import org.jetbrains.kotlin.analysis.api.KaPlatformInterface
import org.jetbrains.kotlin.analysis.api.platform.projectStructure.KotlinCompilerPluginsProvider
import org.jetbrains.kotlin.analysis.api.projectStructure.KaSourceModule
import org.jetbrains.kotlin.analysis.api.standalone.base.declarations.KotlinStandaloneFirCompilerPluginsProvider
import org.jetbrains.kotlin.analysis.api.standalone.buildStandaloneAnalysisAPISession
import org.jetbrains.kotlin.analysis.project.structure.builder.buildKtLibraryModule
import org.jetbrains.kotlin.analysis.project.structure.builder.buildKtSdkModule
import org.jetbrains.kotlin.analysis.project.structure.builder.buildKtSourceModule
import org.jetbrains.kotlin.cli.common.config.kotlinSourceRoots
import org.jetbrains.kotlin.cli.jvm.config.jvmClasspathRoots
import org.jetbrains.kotlin.config.JvmTarget
import org.jetbrains.kotlin.config.friendPaths
import org.jetbrains.kotlin.config.jdkHome
import org.jetbrains.kotlin.config.jvmTarget
import org.jetbrains.kotlin.config.languageVersionSettings
import org.jetbrains.kotlin.platform.jvm.JvmPlatforms
import org.jetbrains.kotlin.psi.KtFile

/**
 * Per-target Kotlin Analysis API + generated-bytecode symbol indexer. Runs independently per Bazel
 * Kotlin target (parallel and incrementally cached on RBE) and emits a [SymbolIndexFormat.Index].
 */
object SymbolIndexerMain {
    @JvmStatic
    fun main(rawArgs: Array<String>) {
        val parser = ArgParser.parse(expandArgs(rawArgs))
        val outPath = requireNotNull(parser.path("--out", absolute = true)) { "--out is required" }
        val languageVersion = parser.string("--language-version", "2.5")
        val apiVersion = parser.string("--api-version", "2.5")
        val jvmTarget = parser.string("--jvm-target", "17")
        val srcs = parser.paths("--src", absolute = true)
        val logicalPaths = parser.strings("--logical-src")
        val classpath = parser.paths("--cp", absolute = true)
        val compiledJars = parser.paths("--compiled-jar", absolute = true)
        val resourceJars = parser.paths("--resource-jar", absolute = true)
        val freeCompilerArgs = parser.strings("--compiler-arg")
        parser.requireAllConsumed()

        require(srcs.size == logicalPaths.size) {
            "--src (${srcs.size}) and --logical-src (${logicalPaths.size}) count mismatch"
        }
        val pathMap = srcs.indices.associate { srcs[it].normalize() to logicalPaths[it] }

        val index = indexTarget(
            srcs = srcs,
            pathMap = pathMap,
            classpath = classpath,
            compiledJars = compiledJars,
            resourceJars = resourceJars,
            languageVersion = languageVersion,
            apiVersion = apiVersion,
            jvmTarget = jvmTarget,
            freeCompilerArgs = freeCompilerArgs,
        )
        SymbolIndexFormat.write(outPath, index)
        exitProcess(0)
    }

    internal fun indexTarget(
        srcs: List<Path>,
        pathMap: Map<Path, String>,
        classpath: List<Path>,
        compiledJars: List<Path>,
        resourceJars: List<Path>,
        languageVersion: String,
        apiVersion: String,
        jvmTarget: String,
        freeCompilerArgs: List<String>,
    ): SymbolIndexFormat.Index {
        val decls = ArrayList<SymbolIndexFormat.Decl>()
        val refs = LinkedHashSet<SymbolIndexFormat.Ref>()
        val bytecodeClasses = HashSet<String>()
        val bytecodeMembers = HashSet<String>()
        val serviceProviders = HashSet<String>()

        if (srcs.isNotEmpty()) {
            val disposable = Disposer.newDisposable()
            try {
                val configuration = createCompilerConfiguration(
                    pathsToAnalyze = srcs,
                    classpath = classpath,
                    apiVersion = apiVersion,
                    languageVersion = languageVersion,
                    jvmTarget = jvmTarget,
                    jdkHome = null,
                    freeCompilerArgs = freeCompilerArgs,
                    printStream = PrintStream(OutputStream.nullOutputStream()),
                    disposable = disposable,
                )
                var sourceModule: KaSourceModule? = null
                buildStandaloneAnalysisAPISession(disposable) {
                    @OptIn(KaPlatformInterface::class, KaImplementationDetail::class)
                    registerProjectService(
                        KotlinCompilerPluginsProvider::class.java,
                        KotlinStandaloneFirCompilerPluginsProvider(configuration),
                    )
                    buildKtModuleProvider {
                        val targetPlatform = JvmPlatforms.jvmPlatformByTargetVersion(
                            configuration.jvmTarget ?: JvmTarget.DEFAULT,
                        )
                        platform = targetPlatform
                        val jdk = configuration.jdkHome?.let { jdkHome ->
                            buildKtSdkModule {
                                addBinaryRootsFromJdkHome(jdkHome.toPath(), isJre = false)
                                platform = targetPlatform
                                libraryName = "jdk"
                            }
                        }
                        val friends = configuration.friendPaths.takeIf { it.isNotEmpty() }
                            ?.let { paths ->
                                buildKtLibraryModule {
                                    platform = targetPlatform
                                    paths.forEach { addBinaryRoot(toPath(it)) }
                                    libraryName = "friendDependencies"
                                }
                            }
                        val deps = buildKtLibraryModule {
                            platform = targetPlatform
                            addBinaryRoots(configuration.jvmClasspathRoots.map { it.toPath() })
                            libraryName = "regularDependencies"
                        }
                        val mod = buildKtSourceModule {
                            addSourceRoots(configuration.kotlinSourceRoots.map { toPath(it.path) })
                            platform = targetPlatform
                            moduleName = "source"
                            jdk?.let { addRegularDependency(it) }
                            friends?.let {
                                addFriendDependency(it)
                                addRegularDependency(it)
                            }
                            addRegularDependency(deps)
                            languageVersionSettings = configuration.languageVersionSettings
                        }
                        sourceModule = mod
                        addModule(mod)
                    }
                }

                @OptIn(KaExperimentalApi::class)
                val ktFiles = requireNotNull(sourceModule).psiRoots.filterIsInstance<KtFile>()
                for (ktFile in ktFiles) {
                    val filePath = ktFile.virtualFilePath
                    val logical = pathMap[Path.of(filePath).normalize()] ?: filePath
                    KotlinSymbolExtractor.extract(ktFile, logical, decls, refs)
                }
            } finally {
                Disposer.dispose(disposable)
            }
        }

        GeneratedBytecodeScanner.scanJars(
            compiledJars = compiledJars,
            resourceJars = resourceJars,
            handwrittenFileNames = srcs.map { it.fileName.toString() }.toSet(),
            bytecodeClasses = bytecodeClasses,
            bytecodeMembers = bytecodeMembers,
            serviceProviders = serviceProviders,
        )

        return SymbolIndexFormat.Index(
            decls = decls,
            refs = refs.toList(),
            bytecodeClasses = bytecodeClasses,
            bytecodeMembers = bytecodeMembers,
            serviceProviders = serviceProviders,
        )
    }

    private fun expandArgs(rawArgs: Array<String>): Array<String> {
        if (rawArgs.none { it.startsWith("@") }) return rawArgs
        return buildList(rawArgs.size) {
            for (arg in rawArgs) {
                if (arg.startsWith("@") && arg.length > 1) {
                    addAll(
                        Files.readAllLines(Path.of(arg.substring(1)), StandardCharsets.UTF_8)
                            .filter { it.isNotEmpty() },
                    )
                } else {
                    add(arg)
                }
            }
        }.toTypedArray()
    }
}
