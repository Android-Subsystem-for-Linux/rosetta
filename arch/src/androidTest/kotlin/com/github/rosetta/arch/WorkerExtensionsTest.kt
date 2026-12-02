package com.github.rosetta.arch

import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.arch.parcel.RoleKey
import com.github.rosetta.arch.parcel.WorkerId
import com.github.rosetta.arch.parcel.WorkerLaunch
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class WorkerExtensionsTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val launch = WorkerLaunch(WorkerId("worker-1"), RoleKey("sentry"), RoleKey("sentry"))

    private fun factory(
        name: String,
        onBound: suspend (String, ExtensionEnvironment) -> Unit = { _, _ -> },
        onClose: suspend (String) -> Unit = {},
    ): ExtensionFactory<String> = object : ExtensionFactory<String> {
        override val key = ExtensionKey(name)
        override val argumentsType = String::class.java
        override fun create(arguments: String, environment: ExtensionEnvironment) =
            object : Extension<String>(arguments, environment) {
                override suspend fun bound() = onBound(arguments, environment)
                override suspend fun close() = onClose(arguments)
            }
    }

    @Test
    fun selectsRequestedExtensionsOpensInOrderAndClosesInReverse() = runBlocking(Dispatchers.IO) {
        val events = mutableListOf<String>()
        val childCancelled = CompletableDeferred<Unit>()
        val registry = ExtensionFactoryRegistry(
            listOf(
                factory(
                    "first",
                    onBound = { arg, env ->
                        events += "bound:first:$arg"
                        env.scope.launch {
                            try {
                                CompletableDeferred<Unit>().await()
                            } finally {
                                childCancelled.complete(Unit)
                            }
                        }
                    },
                    onClose = { arg -> events += "close:first:$arg" },
                ),
                factory(
                    "second",
                    onBound = { arg, _ -> events += "bound:second:$arg" },
                    onClose = { arg -> events += "close:second:$arg" },
                ),
                factory(
                    "unused",
                    onBound = { arg, _ -> events += "bound:unused:$arg" },
                ),
            ),
        )
        val workerScope = CoroutineScope(coroutineContext + SupervisorJob())
        try {
            val active = WorkerExtensions.open(
                context,
                launch,
                workerScope,
                listOf(
                    ExtensionRequest(ExtensionKey("first"), "c1"),
                    ExtensionRequest(ExtensionKey("missing-opt"), "ignored", optional = true),
                    ExtensionRequest(ExtensionKey("second"), "c2"),
                ),
                registry,
            )
            assertEquals(listOf("bound:first:c1", "bound:second:c2"), events)
            assertFalse(childCancelled.isCompleted)

            active.close()

            assertEquals(
                listOf("bound:first:c1", "bound:second:c2", "close:second:c2", "close:first:c1"),
                events,
            )
            assertTrue(childCancelled.isCompleted)
        } finally {
            workerScope.cancel()
        }
    }

    @Test
    fun partialOpenClosesEarlierExtensionsAndPreservesErrors() = runBlocking(Dispatchers.IO) {
        val closed = mutableListOf<String>()
        val failed = IllegalStateException("open")
        val closeError = IllegalArgumentException("close")
        val registry = ExtensionFactoryRegistry(
            listOf(
                factory("first", onClose = { closed += it }),
                factory(
                    "second",
                    onClose = {
                        closed += "second"
                        throw closeError
                    },
                ),
                factory("third", onBound = { _, _ -> throw failed }),
            ),
        )
        val workerScope = CoroutineScope(coroutineContext + SupervisorJob())
        try {
            val error = runCatching {
                WorkerExtensions.open(
                    context,
                    launch,
                    workerScope,
                    listOf(
                        ExtensionRequest(ExtensionKey("first"), "first"),
                        ExtensionRequest(ExtensionKey("second"), "second"),
                        ExtensionRequest(ExtensionKey("third"), "third"),
                    ),
                    registry,
                )
            }.exceptionOrNull()

            assertSame(failed, error)
            assertEquals(listOf(closeError), failed.suppressed.toList())
            assertEquals(listOf("second", "first"), closed)
        } finally {
            workerScope.cancel()
        }
    }

    @Test
    fun missingRequiredExtensionFails() = runBlocking(Dispatchers.IO) {
        val registry = ExtensionFactoryRegistry(emptyList())
        val workerScope = CoroutineScope(coroutineContext + SupervisorJob())
        try {
            val error = runCatching {
                WorkerExtensions.open(
                    context,
                    launch,
                    workerScope,
                    listOf(ExtensionRequest(ExtensionKey("required"), "arg")),
                    registry,
                )
            }.exceptionOrNull()
            assertTrue(error is IllegalArgumentException)
        } finally {
            workerScope.cancel()
        }
    }
}
