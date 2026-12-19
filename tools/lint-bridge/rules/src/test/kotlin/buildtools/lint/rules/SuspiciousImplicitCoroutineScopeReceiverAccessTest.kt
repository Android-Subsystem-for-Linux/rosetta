package buildtools.lint.rules

import dev.detekt.tooling.api.AnalysisMode
import dev.detekt.tooling.api.DetektProvider
import dev.detekt.tooling.api.spec.ProcessingSpec
import dev.detekt.tooling.api.spec.RulesSpec
import java.io.OutputStream
import java.io.PrintStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import kotlinx.coroutines.CoroutineScope
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SuspiciousImplicitCoroutineScopeReceiverAccessTest {
    @Test
    fun reportsImplicitCoroutineScopeAcrossSuspendBoundary() {
        val findings = analyzeSource(
            """
            import kotlinx.coroutines.CoroutineScope
            import kotlinx.coroutines.Dispatchers
            import kotlinx.coroutines.coroutineScope
            import kotlinx.coroutines.flow.Flow
            import kotlinx.coroutines.flow.collectLatest
            import kotlinx.coroutines.launch

            suspend fun badCollect(flow: Flow<Int>) = coroutineScope {
                flow.collect { value ->
                    launch(Dispatchers.IO) { value.toString() }
                }
            }

            suspend fun badCollectLatest(flow: Flow<Int>) = coroutineScope {
                flow.collectLatest { value ->
                    launch { value.toString() }
                }
            }

            suspend fun badLocalSuspend() = coroutineScope {
                suspend fun helper() {
                    launch { }
                }
                helper()
            }

            class ScopeHolder(private val delegate: CoroutineScope) : CoroutineScope by delegate {
                suspend fun badMemberSuspend() {
                    launch { }
                }
            }
            """.trimIndent(),
        )
        assertEquals(listOf(10, 16, 22, 29), findings)
    }

    @Test
    fun allowsStructuredExplicitInlineAndSelectReceivers() {
        val findings = analyzeSource(
            """
            import kotlinx.coroutines.Dispatchers
            import kotlinx.coroutines.async
            import kotlinx.coroutines.awaitAll
            import kotlinx.coroutines.channels.Channel
            import kotlinx.coroutines.coroutineScope
            import kotlinx.coroutines.flow.Flow
            import kotlinx.coroutines.flow.channelFlow
            import kotlinx.coroutines.launch
            import kotlinx.coroutines.selects.select
            import kotlinx.coroutines.sync.Mutex
            import kotlinx.coroutines.sync.withLock

            suspend fun okExplicitAndStructured(flow: Flow<Int>, items: List<Int>, mutex: Mutex) =
                coroutineScope {
                    launch { }
                    items.map { async { it } }.awaitAll()
                    mutex.withLock { launch { } }
                    flow.collect { value ->
                        this@coroutineScope.launch(Dispatchers.IO) { value.toString() }
                        coroutineScope { launch { value.toString() } }
                    }
                }

            fun okChannelFlowSend(requests: Flow<Int>): Flow<Int> = channelFlow {
                coroutineScope {
                    launch {
                        requests.collect { value -> send(value) }
                    }
                }
            }

            suspend fun okSelect(ch: Channel<Int>) = coroutineScope {
                select<Unit> {
                    ch.onReceive { launch { } }
                }
            }
            """.trimIndent(),
        )
        assertTrue("Unexpected findings on lines: $findings", findings.isEmpty())
    }

    private fun analyzeSource(source: String): List<Int> {
        val workDir = Files.createTempDirectory("coroutine-ide-rule-test-")
        try {
            val srcFile = workDir.resolve("Sample.kt")
            val cfgFile = workDir.resolve("detekt.yml")
            Files.writeString(srcFile, source, StandardCharsets.UTF_8)
            Files.writeString(
                cfgFile,
                """
                config:
                  validation: true
                coroutines-ide:
                  active: true
                  SuspiciousImplicitCoroutineScopeReceiverAccess:
                    active: true
                """.trimIndent(),
                StandardCharsets.UTF_8,
            )
            val nullStream = PrintStream(OutputStream.nullOutputStream())
            val spec = ProcessingSpec {
                project {
                    basePath = workDir
                    inputPaths = listOf(srcFile)
                    analysisMode = AnalysisMode.Full
                }
                config {
                    configPaths = listOf(cfgFile)
                    useDefaultConfig = false
                    shouldValidateBeforeAnalysis = true
                }
                rules {
                    failurePolicy = RulesSpec.FailurePolicy.NeverFail
                }
                compiler {
                    jvmTarget = "17"
                    languageVersion = "2.5"
                    apiVersion = "2.5"
                    classpath = ANALYSIS_CLASSPATH
                }
                logging {
                    outputChannel = nullStream
                    errorChannel = nullStream
                }
            }
            val result = DetektProvider.load().get(spec).run()
            assertTrue("Analysis failed: ${result.error}", result.error == null)
            return requireNotNull(result.container).issues
                .filter { it.ruleInstance.id == "SuspiciousImplicitCoroutineScopeReceiverAccess" }
                .map { it.location.source.line }
                .sorted()
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    companion object {
        private val ANALYSIS_CLASSPATH: List<Path> = listOf(
            Path.of(Unit::class.java.protectionDomain.codeSource.location.toURI()),
            Path.of(CoroutineScope::class.java.protectionDomain.codeSource.location.toURI()),
        ).distinct()
    }
}
