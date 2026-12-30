package buildtools.lint.unused

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.PrintStream
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.add
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class UnusedSymbolsTest {
    @Test
    fun detectsUnusedPublicAndInternalSymbolsAndWriteOnlyVarsAcrossModules() {
        val findings = analyzeFiles(
            "sample/Lib.kt" to """
                package sample

                typealias UnusedAlias = String
                typealias UsedAlias = Int

                enum class Mode { USED_MODE, UNUSED_MODE }

                interface Worker {
                    fun usedWork()
                    fun unusedWork()
                }

                class WorkerImpl : Worker {
                    override fun usedWork() = Unit
                    override fun unusedWork() = Unit
                }

                class Service(
                    val usedProp: UsedAlias,
                    val unusedProp: Int,
                    var writeOnlyProp: Int,
                ) {
                    internal var internalWriteOnly = 0
                    internal fun unusedInternalFn() = 1
                    fun usedFn(): Mode = Mode.USED_MODE
                    fun unusedPublicFn() = 2
                }

                class CompletelyUnusedClass {
                    val nestedInsideDeadClass = 1
                }
            """.trimIndent(),
            "sample/App.kt" to """
                package sample

                fun main() {
                    val w: Worker = WorkerImpl()
                    w.usedWork()
                    val s = Service(1, 2, 3)
                    s.writeOnlyProp = 10
                    s.internalWriteOnly = 20
                    println(s.usedProp)
                    println(s.usedFn())
                }
            """.trimIndent(),
        )
        assertEquals(
            listOf(
                "sample/Lib.kt:3: Unused public typealias `UnusedAlias` [UnusedSymbol]",
                "sample/Lib.kt:6: Unused public enum entry `UNUSED_MODE` [UnusedSymbol]",
                "sample/Lib.kt:10: Unused public function `unusedWork` [UnusedSymbol]",
                "sample/Lib.kt:20: Unused public property `unusedProp` [UnusedSymbol]",
                "sample/Lib.kt:21: Property `writeOnlyProp` (public) " +
                    "is assigned but never read [UnusedSymbol]",
                "sample/Lib.kt:23: Property `internalWriteOnly` (internal) " +
                    "is assigned but never read [UnusedSymbol]",
                "sample/Lib.kt:24: Unused internal function `unusedInternalFn` [UnusedSymbol]",
                "sample/Lib.kt:26: Unused public function `unusedPublicFn` [UnusedSymbol]",
                "sample/Lib.kt:29: Unused public class `CompletelyUnusedClass` [UnusedSymbol]",
            ),
            findings,
        )
    }

    @Test
    fun detectsEffectivePrivateWriteOnlyAndCyclicPrivateDeadCode() {
        val findings = analyzeFiles(
            "sample/PrivateDead.kt" to """
                package sample

                private typealias UnusedPrivateAlias = Map<String, Int>
                private typealias UsedPrivateAlias = List<String>

                class Container {
                    private companion object {
                        const val UNUSED_CONST = "a"
                        const val USED_CONST = "b"
                        fun unusedCompanionFun() = 1
                        fun usedCompanionFun() = USED_CONST
                    }

                    private class Helper(
                        val unusedCtorProp: Int,
                        val usedCtorProp: Int,
                        var writeOnlyCtorVar: Int,
                    ) {
                        val unusedBodyProp = 1
                        fun unusedBodyFun() = 2
                        fun usedBodyFun() = usedCtorProp
                    }

                    private enum class State { USED, UNUSED }

                    private var writeOnlyPrivate = 0
                    private var customSetter = 0
                        set(value) {
                            field = value
                            println(value)
                        }

                    private fun cycleA(): Int = cycleB()
                    private fun cycleB(): Int = cycleA()

                    fun run(items: UsedPrivateAlias): Int {
                        writeOnlyPrivate = 1
                        customSetter = 2
                        val h = Helper(1, items.size, 3)
                        h.writeOnlyCtorVar = 4
                        return h.usedBodyFun() + usedCompanionFun().length + State.USED.ordinal
                    }
                }

                fun main() {
                    println(Container().run(listOf("x")))
                }
            """.trimIndent(),
        )
        assertEquals(
            listOf(
                "sample/PrivateDead.kt:3: Unused private typealias `UnusedPrivateAlias` [UnusedSymbol]",
                "sample/PrivateDead.kt:8: Unused private property `UNUSED_CONST` [UnusedSymbol]",
                "sample/PrivateDead.kt:10: Unused private function `unusedCompanionFun` [UnusedSymbol]",
                "sample/PrivateDead.kt:15: Unused private property `unusedCtorProp` [UnusedSymbol]",
                "sample/PrivateDead.kt:17: Property `writeOnlyCtorVar` (private) " +
                    "is assigned but never read [UnusedSymbol]",
                "sample/PrivateDead.kt:19: Unused private property `unusedBodyProp` [UnusedSymbol]",
                "sample/PrivateDead.kt:20: Unused private function `unusedBodyFun` [UnusedSymbol]",
                "sample/PrivateDead.kt:24: Unused private enum entry `UNUSED` [UnusedSymbol]",
                "sample/PrivateDead.kt:26: Property `writeOnlyPrivate` (private) " +
                    "is assigned but never read [UnusedSymbol]",
                "sample/PrivateDead.kt:33: Unused private function `cycleA` [UnusedSymbol]",
                "sample/PrivateDead.kt:34: Unused private function `cycleB` [UnusedSymbol]",
            ),
            findings,
        )
    }

    @Test
    fun respectsDataClassPropertiesEnumEntriesAndCompanionFactories() {
        val findings = analyzeFiles(
            "sample/Entry.kt" to """
                package sample

                class Host {
                    private data class Key(val a: Int, val b: String) {
                        companion object {
                            fun of(x: Int) = Key(x, x.toString())
                        }
                    }

                    private enum class Color { RED, GREEN }

                    private var lastKey: Key? = null

                    fun check(x: Int): Boolean {
                        val next = Key.of(x)
                        val same = next == lastKey
                        lastKey = next
                        return same && Color.entries.isNotEmpty()
                    }
                }

                fun main() {
                    println(Host().check(1))
                }
            """.trimIndent(),
        )
        assertTrue("Unexpected findings: $findings", findings.isEmpty())
    }

    @Test
    fun collectXmlReferencedClassesMatchesArbitraryPackagePrefixes() {
        val xml = Files.createTempFile("manifest-", ".xml")
        try {
            Files.writeString(
                xml,
                """
                <manifest package="dev.example.app"
                    xmlns:android="http://schemas.android.com/apk/res/android">
                    <application android:name=".MainApp">
                        <provider android:name="androidx.startup.InitializationProvider" />
                        <service android:name="io.example.WorkerService" />
                        <receiver android:name="net.example.BootReceiver" />
                        <activity android:name="com.example.MainActivity" />
                    </application>
                </manifest>
                """.trimIndent(),
                StandardCharsets.UTF_8,
            )
            val refs = HashSet<String>()
            UnusedSymbolsAnalyzerMain.collectXmlReferencedClasses(xml, refs)
            assertTrue("dev/example/app/MainApp" in refs)
            assertTrue("androidx/startup/InitializationProvider" in refs)
            assertTrue("io/example/WorkerService" in refs)
            assertTrue("net/example/BootReceiver" in refs)
            assertTrue("com/example/MainActivity" in refs)
        } finally {
            Files.deleteIfExists(xml)
        }
    }

    @Test
    fun persistentWorkerHandlesMultipleIsolatedRequestsAndRecoversFromErrors() {
        val workDir = Files.createTempDirectory("symbol-indexer-worker-test-")
        try {
            val srcA = workDir.resolve("Sample.kt")
            val srcB = workDir.resolve("Other.kt")
            val out1 = workDir.resolve("req1.kindex")
            val out3 = workDir.resolve("req3.kindex")
            val param1 = workDir.resolve("req1.params")
            val param3 = workDir.resolve("req3.params")

            Files.writeString(
                srcA,
                """
                package sample

                class FirstOnly
                """.trimIndent(),
                StandardCharsets.UTF_8,
            )
            Files.writeString(
                srcB,
                """
                package sample

                class SecondOnly
                """.trimIndent(),
                StandardCharsets.UTF_8,
            )
            Files.writeString(
                param1,
                buildString {
                    appendLine("--out")
                    appendLine(out1)
                    appendLine("--src")
                    appendLine(srcA)
                    appendLine("--logical-src")
                    appendLine("sample/Sample.kt")
                    for (cp in STDLIB_CP) {
                        appendLine("--cp")
                        appendLine(cp)
                    }
                },
                StandardCharsets.UTF_8,
            )
            Files.writeString(
                param3,
                buildString {
                    appendLine("--out")
                    appendLine(out3)
                    appendLine("--src")
                    appendLine(srcB)
                    appendLine("--logical-src")
                    appendLine("sample/Other.kt")
                    for (cp in STDLIB_CP) {
                        appendLine("--cp")
                        appendLine(cp)
                    }
                },
                StandardCharsets.UTF_8,
            )

            val req1 = buildJsonObject {
                put("requestId", 1)
                putJsonArray("arguments") { add("@$param1") }
            }
            val req2Bad = buildJsonObject {
                put("requestId", 2)
                putJsonArray("arguments") { add("--unknown-flag") }
            }
            val req3 = buildJsonObject {
                put("requestId", 3)
                putJsonArray("arguments") { add("@$param3") }
            }

            val ndjson = listOf(req1, req2Bad, req3).joinToString("\n", postfix = "\n")
            val outBytes = ByteArrayOutputStream()
            SymbolIndexerMain.runWorkerLoop(
                ByteArrayInputStream(ndjson.toByteArray(StandardCharsets.UTF_8)),
                PrintStream(outBytes, true, StandardCharsets.UTF_8),
            )

            val responses = outBytes.toString(StandardCharsets.UTF_8)
                .lineSequence()
                .filter { it.isNotBlank() }
                .map { Json.parseToJsonElement(it).jsonObject }
                .toList()
            assertEquals(3, responses.size)
            assertEquals(0, responses[0].getValue("exitCode").jsonPrimitive.int)
            assertEquals(1, responses[0].getValue("requestId").jsonPrimitive.int)
            assertEquals(1, responses[1].getValue("exitCode").jsonPrimitive.int)
            assertEquals(2, responses[1].getValue("requestId").jsonPrimitive.int)
            assertTrue(responses[1].getValue("output").jsonPrimitive.content.isNotBlank())
            assertEquals(0, responses[2].getValue("exitCode").jsonPrimitive.int)
            assertEquals(3, responses[2].getValue("requestId").jsonPrimitive.int)

            val idx1 = SymbolIndexFormat.read(out1)
            val idx3 = SymbolIndexFormat.read(out3)
            assertEquals(listOf("FirstOnly"), idx1.decls.map { it.name })
            assertEquals(listOf("SecondOnly"), idx3.decls.map { it.name })
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    @Test
    fun persistentWorkerPropagatesVirtualMachineError() {
        val req = buildJsonObject {
            put("requestId", 7)
            putJsonArray("arguments") { add("--dummy") }
        }
        val ndjson = "$req\n"
        val outBytes = ByteArrayOutputStream()
        var caught: VirtualMachineError? = null
        try {
            SymbolIndexerMain.runWorkerLoop(
                ByteArrayInputStream(ndjson.toByteArray(StandardCharsets.UTF_8)),
                PrintStream(outBytes, true, StandardCharsets.UTF_8),
            ) {
                throw OutOfMemoryError("simulated OOM")
            }
        } catch (e: VirtualMachineError) {
            caught = e
        }
        assertTrue(
            "Expected VirtualMachineError to propagate, got $caught",
            caught is OutOfMemoryError,
        )
        assertTrue("Worker must not emit a normal response on OOM", outBytes.size() == 0)
    }

    private fun analyzeFiles(vararg files: Pair<String, String>): List<String> {
        val workDir = Files.createTempDirectory("unused-symbols-test-")
        try {
            val srcs = ArrayList<Path>(files.size)
            val pathMap = HashMap<Path, String>(files.size)
            for ((logical, content) in files) {
                val p = workDir.resolve(logical.substringAfterLast('/'))
                Files.writeString(p, content, StandardCharsets.UTF_8)
                srcs.add(p)
                pathMap[p.normalize()] = logical
            }
            val index = SymbolIndexerMain.indexTarget(
                srcs = srcs,
                pathMap = pathMap,
                classpath = STDLIB_CP,
                compiledJars = emptyList(),
                resourceJars = emptyList(),
                languageVersion = "2.5",
                apiVersion = "2.5",
                jvmTarget = "17",
                friends = emptyList(),
            )
            return UnusedSymbolsAnalyzerMain.analyze(listOf(index))
                .map { "${it.file}:${it.line}: ${it.message}" }
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }

    companion object {
        private val STDLIB_CP: List<Path> = listOf(
            Path.of(Unit::class.java.protectionDomain.codeSource.location.toURI()),
        ).distinct()
    }
}
