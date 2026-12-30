package buildtools.lint.unused

import buildtools.common.ArgParser
import buildtools.common.BridgeSupport
import com.intellij.core.CoreApplicationEnvironment
import com.intellij.openapi.util.Disposer
import com.intellij.psi.PackageDirectoryProvider
import com.intellij.psi.impl.file.JavaPackageDirectoryProvider
import java.io.BufferedReader
import java.io.ByteArrayOutputStream
import java.io.InputStream
import java.io.InputStreamReader
import java.io.PrintStream
import java.nio.charset.StandardCharsets
import java.nio.file.Path
import kotlin.io.path.Path as toPath
import kotlin.system.exitProcess
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.jetbrains.kotlin.analysis.api.KaExperimentalApi
import org.jetbrains.kotlin.analysis.api.projectStructure.KaSourceModule
import org.jetbrains.kotlin.analysis.api.standalone.buildStandaloneAnalysisAPISession
import org.jetbrains.kotlin.analysis.project.structure.builder.buildKtLibraryModule
import org.jetbrains.kotlin.analysis.project.structure.builder.buildKtSdkModule
import org.jetbrains.kotlin.analysis.project.structure.builder.buildKtSourceModule
import org.jetbrains.kotlin.config.ApiVersion
import org.jetbrains.kotlin.config.JvmTarget
import org.jetbrains.kotlin.config.LanguageVersion
import org.jetbrains.kotlin.config.LanguageVersionSettingsImpl
import org.jetbrains.kotlin.platform.jvm.JvmPlatforms
import org.jetbrains.kotlin.psi.KtFile

/**
 * Per-target Kotlin Analysis API + generated-bytecode symbol indexer. Supports both single-shot
 * invocations and Bazel JSON Persistent Worker mode (`--persistent_worker`) for local and RBE
 * worker reuse, emitting a deterministic [SymbolIndexFormat.Index].
 */
object SymbolIndexerMain {
    @JvmStatic
    fun main(rawArgs: Array<String>) {
        if (rawArgs.size == 1 && rawArgs[0] == "--persistent_worker") {
            try {
                runWorkerLoop(System.`in`, System.out)
            } catch (e: VirtualMachineError) {
                try {
                    e.printStackTrace(System.err)
                } catch (_: Throwable) {
                    // Best-effort diagnostics before terminating the unhealthy JVM.
                }
                exitProcess(1)
            }
            // IntelliJ Analysis API spawns non-daemon pooled threads; exit explicitly after EOF.
            exitProcess(0)
        }
        val code = try {
            runOnce(BridgeSupport.expandArgs(rawArgs))
            0
        } catch (t: Throwable) {
            System.err.println(t.stackTraceToString())
            1
        }
        // IntelliJ Analysis API spawns non-daemon pooled threads; exit explicitly on any outcome.
        exitProcess(code)
    }

    internal fun runWorkerLoop(
        input: InputStream,
        realOut: PrintStream,
        handler: (List<String>) -> Unit = ::runOnce,
    ) {
        val reader = BufferedReader(InputStreamReader(input, StandardCharsets.UTF_8))
        while (true) {
            val line = reader.readLine()?.trim() ?: break
            if (line.isEmpty()) continue
            val req = Json.parseToJsonElement(line).jsonObject
            val requestId = req["requestId"]?.jsonPrimitive?.intOrNull ?: 0
            val reqArgs = req["arguments"]?.jsonArray?.map { it.jsonPrimitive.content }.orEmpty()
            val captured = ByteArrayOutputStream()
            val captureStream = PrintStream(captured, true, StandardCharsets.UTF_8)
            var exitCode = 0
            val prevOut = System.out
            val prevErr = System.err
            System.setOut(captureStream)
            System.setErr(captureStream)
            try {
                handler(BridgeSupport.expandArgs(reqArgs))
            } catch (e: VirtualMachineError) {
                // Let OOM / JVM-level failures terminate the worker so Bazel restarts a clean JVM.
                throw e
            } catch (t: Throwable) {
                captureStream.print(t.stackTraceToString())
                exitCode = 1
            } finally {
                captureStream.flush()
                System.setOut(prevOut)
                System.setErr(prevErr)
            }
            val resp = buildJsonObject {
                put("exitCode", exitCode)
                put("output", captured.toString(StandardCharsets.UTF_8))
                if (requestId != 0) put("requestId", requestId)
            }
            realOut.println(resp.toString())
            realOut.flush()
        }
    }

    internal fun runOnce(args: List<String>) {
        val parser = ArgParser.parse(args)
        val outPath = requireNotNull(parser.path("--out", absolute = true)) {
            "--out is required"
        }
        val languageVersion = parser.string("--language-version", "2.5")
        val apiVersion = parser.string("--api-version", "2.5")
        val jvmTarget = parser.string("--jvm-target", "17")
        val srcs = parser.paths("--src", absolute = true)
        val logicalPaths = parser.strings("--logical-src")
        val classpath = parser.paths("--cp", absolute = true)
        val compiledJars = parser.paths("--compiled-jar", absolute = true)
        val resourceJars = parser.paths("--resource-jar", absolute = true)
        val friends = parser.paths("--friend", absolute = true)
        val entryAnnotations = parser.strings("--entry-annotation").toSet()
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
            friends = friends,
            extraEntryAnnotations = entryAnnotations,
        )
        SymbolIndexFormat.write(outPath, index)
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
        friends: List<Path>,
        extraEntryAnnotations: Set<String> = emptySet(),
    ): SymbolIndexFormat.Index {
        val decls = ArrayList<SymbolIndexFormat.Decl>()
        val refs = LinkedHashSet<SymbolIndexFormat.Ref>()
        val bytecodeClasses = HashSet<String>()
        val bytecodeMembers = HashSet<String>()
        val serviceProviders = HashSet<String>()

        if (srcs.isNotEmpty()) {
            val disposable = Disposer.newDisposable()
            try {
                val langVer = LanguageVersion.fromVersionString(languageVersion)
                    ?: LanguageVersion.LATEST_STABLE
                val apiVer = ApiVersion.createByLanguageVersion(
                    LanguageVersion.fromVersionString(apiVersion) ?: langVer,
                )
                val targetPlatform = JvmPlatforms.jvmPlatformByTargetVersion(
                    JvmTarget.fromString(jvmTarget) ?: JvmTarget.DEFAULT,
                )
                val langSettings = LanguageVersionSettingsImpl(langVer, apiVer)
                var sourceModule: KaSourceModule? = null
                buildStandaloneAnalysisAPISession(disposable) {
                    val area = project.extensionArea
                    val epName = PackageDirectoryProvider.EP_NAME.name
                    if (!area.hasExtensionPoint(epName)) {
                        CoreApplicationEnvironment.registerExtensionPoint(
                            area,
                            epName,
                            PackageDirectoryProvider::class.java,
                        )
                    }
                    area.getExtensionPoint<PackageDirectoryProvider>(epName)
                        .registerExtension(JavaPackageDirectoryProvider(), disposable)
                    buildKtModuleProvider {
                        platform = targetPlatform
                        val jdk = buildKtSdkModule {
                            addBinaryRootsFromJdkHome(
                                toPath(System.getProperty("java.home")),
                                isJre = true,
                            )
                            platform = targetPlatform
                            libraryName = "jdk"
                        }
                        val friendModule = friends.takeIf { it.isNotEmpty() }?.let { paths ->
                            buildKtLibraryModule {
                                platform = targetPlatform
                                addBinaryRoots(paths)
                                libraryName = "friendDependencies"
                            }
                        }
                        val deps = buildKtLibraryModule {
                            platform = targetPlatform
                            addBinaryRoots(classpath)
                            libraryName = "regularDependencies"
                        }
                        val mod = buildKtSourceModule {
                            addSourceRoots(srcs)
                            platform = targetPlatform
                            moduleName = "source"
                            addRegularDependency(jdk)
                            friendModule?.let {
                                addFriendDependency(it)
                                addRegularDependency(it)
                            }
                            addRegularDependency(deps)
                            languageVersionSettings = langSettings
                        }
                        sourceModule = mod
                        addModule(mod)
                    }
                }

                @OptIn(KaExperimentalApi::class)
                val ktFiles = requireNotNull(sourceModule).psiRoots.filterIsInstance<KtFile>()
                for (ktFile in ktFiles) {
                    val filePath = ktFile.virtualFilePath
                    val logical = pathMap[toPath(filePath).normalize()] ?: filePath
                    KotlinSymbolExtractor.extract(
                        ktFile,
                        logical,
                        decls,
                        refs,
                        extraEntryAnnotations,
                    )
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
}
