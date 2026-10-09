package com.github.rosetta.lint

import com.android.tools.lint.checks.infrastructure.TestFiles.bytes
import com.android.tools.lint.checks.infrastructure.TestFiles.kotlin
import com.android.tools.lint.checks.infrastructure.TestLintTask.lint
import java.io.File
import kotlinx.coroutines.Job
import org.junit.Test

class DurationOverloadTest {
    @Test
    fun rejectsLegacyOverloadsWithoutRejectingDurationOrUnrelatedMethods() {
        val source = checkNotNull(javaClass.getResourceAsStream("/fixtures/duration-calls.kt.txt"))
            .bufferedReader().use { it.readText() }
        val coroutines = File(Job::class.java.protectionDomain.codeSource.location.toURI())
        lint().issues(DurationOverloadDetector.ISSUE)
            .files(
                kotlin("src/DurationCalls.kt", source),
                bytes("libs/kotlinx-coroutines.jar", coroutines.readBytes()),
            )
            .allowMissingSdk()
            .run()
            .expect(
                """
                src/DurationCalls.kt:8: Warning: Use kotlin.time.Duration instead of the legacy Long overload of delay. [LegacyCoroutineDuration]
                        coroutineDelay(1L)
                        ~~~~~~~~~~~~~~
                src/DurationCalls.kt:9: Warning: Use kotlin.time.Duration instead of the legacy Long overload of withTimeout. [LegacyCoroutineDuration]
                        withTimeout(1L) { Unit }
                        ~~~~~~~~~~~
                src/DurationCalls.kt:10: Warning: Use kotlin.time.Duration instead of the legacy Long overload of withTimeoutOrNull. [LegacyCoroutineDuration]
                        withTimeoutOrNull(1L) { Unit }
                        ~~~~~~~~~~~~~~~~~
                0 errors, 3 warnings
                """.trimIndent(),
            )
    }
}
