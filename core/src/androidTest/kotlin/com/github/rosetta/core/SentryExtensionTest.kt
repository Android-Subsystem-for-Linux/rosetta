package com.github.rosetta.core

import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.arch.SentryExtension
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Test

class SentryExtensionTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext

    @Test
    fun partialOpenClosesEarlierHandlesAndPreservesTheOpenError() {
        val closed = mutableListOf<String>()
        val failed = IllegalStateException("open")
        val closeError = IllegalArgumentException("close")
        val providers = listOf(
            SentryExtension { _, id -> AutoCloseable { closed += id } },
            SentryExtension { _, _ ->
                AutoCloseable {
                    closed += "second"
                    throw closeError
                }
            },
            SentryExtension { _, _ -> throw failed },
        )

        val error = runCatching {
            SentryRole.openExtensions(context, "first", providers)
        }.exceptionOrNull()

        assertSame(failed, error)
        assertEquals(listOf(closeError), failed.suppressed.toList())
        assertEquals(listOf("second", "first"), closed)
    }
}
