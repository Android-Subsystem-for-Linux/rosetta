package buildtools.lint.checks

import com.android.tools.lint.Main as LintMain
import java.nio.charset.StandardCharsets
import java.nio.file.Files
import java.nio.file.Path
import kotlinx.coroutines.CoroutineScope
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class KotlinPolicyDetectorTest {
    @Test
    fun reportsPolicyViolationsInProductionSourcesAndRespectsSuppressAndTestExclusions() {
        val workDir = Files.createTempDirectory("kotlin-policy-test-")
        try {
            val mainSrc = workDir.resolve("src/main/kotlin/sample/Sample.kt")
            val testSrc = workDir.resolve("src/test/kotlin/sample/SampleTest.kt")
            Files.createDirectories(mainSrc.parent)
            Files.createDirectories(testSrc.parent)

            Files.writeString(
                mainSrc,
                """
                package sample

                import java.util.concurrent.Executors
                import kotlinx.coroutines.GlobalScope
                import kotlinx.coroutines.NonCancellable
                import kotlinx.coroutines.withContext

                class Sample {
                    fun bad(s: String?, other: String): Int {
                        val exec = Executors.newSingleThreadExecutor()
                        exec.shutdown()
                        val len = s!!.length
                        if (s === other) System.gc()
                        try {
                            return len
                        } catch (e: IllegalStateException) {
                            return 0
                        } catch (expected: NumberFormatException) {
                            return 1
                        } finally {
                            return 2
                        }
                    }

                    suspend fun badSuspend(x: Throwable) {
                        GlobalScope.toString()
                        Thread.sleep(10L)
                        x.printStackTrace()
                        try {
                            helper()
                        } finally {
                            helper()
                            withContext(NonCancellable) { safeHelper() }
                            if (x.message == "boom") throw IllegalStateException()
                        }
                    }

                    @Suppress("ExplicitGarbageCollectionCall")
                    fun suppressedGc() {
                        System.gc()
                    }

                    private suspend fun helper() = Unit

                    private suspend fun safeHelper() = Unit
                }
                """.trimIndent(),
                StandardCharsets.UTF_8,
            )

            Files.writeString(
                testSrc,
                """
                package sample

                import java.util.concurrent.Executors

                class SampleTest {
                    fun allowedInTests(s: String?): Int {
                        Executors.newSingleThreadExecutor().shutdown()
                        return s!!.length
                    }
                }
                """.trimIndent(),
                StandardCharsets.UTF_8,
            )

            val checksJar = Path.of(
                KotlinPolicyIssueRegistry::class.java.protectionDomain.codeSource.location.toURI(),
            )
            val stdlibJar = Path.of(Unit::class.java.protectionDomain.codeSource.location.toURI())
            val coroutinesJar = Path.of(
                CoroutineScope::class.java.protectionDomain.codeSource.location.toURI(),
            )
            val cacheDir = Files.createDirectories(workDir.resolve("cache"))
            val projectXml = workDir.resolve("project.xml")
            val reportFile = workDir.resolve("report.txt")

            Files.writeString(
                projectXml,
                """
                <?xml version="1.0" encoding="utf-8"?>
                <project>
                  <root dir="$workDir"/>
                  <cache dir="$cacheDir"/>
                  <module name="sample" android="false" library="true">
                    <src file="$mainSrc"/>
                    <src file="$testSrc" test="true"/>
                    <classpath jar="$stdlibJar"/>
                    <classpath jar="$coroutinesJar"/>
                    <lint-checks jar="$checksJar"/>
                  </module>
                </project>
                """.trimIndent(),
                StandardCharsets.UTF_8,
            )

            val checkIds = KotlinPolicyDetector.ISSUES.joinToString(",") { it.id }
            LintMain().run(
                arrayOf(
                    "--project",
                    projectXml.toString(),
                    "--offline",
                    "--check",
                    checkIds,
                    "--text",
                    reportFile.toString(),
                ),
            )

            val report = Files.readString(reportFile, StandardCharsets.UTF_8)
            for (expectedId in listOf(
                "ForbiddenImport",
                "UnsafeCallOnNullableType",
                "AvoidReferentialEquality",
                "ExplicitGarbageCollectionCall",
                "SwallowedException",
                "ReturnFromFinally",
                "ThrowingExceptionFromFinally",
                "GlobalCoroutineUsage",
                "SleepInsteadOfDelay",
                "PrintStackTrace",
                "SuspendFunInFinallySection",
            )) {
                assertTrue("Expected [$expectedId] in report:\n$report", "[$expectedId" in report)
            }
            assertFalse("Test source should be excluded:\n$report", "SampleTest.kt" in report)
            assertFalse("Suppressed GC should not report:\n$report", "suppressedGc" in report)
            assertFalse(
                "NonCancellable cleanup should not report:\n$report",
                "safeHelper" in report,
            )
        } finally {
            workDir.toFile().deleteRecursively()
        }
    }
}
