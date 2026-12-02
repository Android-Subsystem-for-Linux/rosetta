package com.github.rosetta.arch

import android.content.Context
import com.github.rosetta.arch.parcel.WorkerLaunch
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.job
import kotlinx.coroutines.withContext

/**
 * Worker-owned lifecycle manager for the [Extension] instances chosen by a [Role].
 *
 * Opening rolls back earlier extensions in reverse order on failure and preserves suppressed close
 * errors; [close] shuts down active extensions in reverse order and cancels their child scopes.
 */
internal class WorkerExtensions private constructor(private val active: List<Active>) {
    private class Active(val extension: Extension<*>, val scope: CoroutineScope) {
        suspend fun close() {
            var failure: Throwable? = null
            try {
                extension.close()
            } catch (error: Throwable) {
                failure = error
            } finally {
                try {
                    scope.coroutineContext.job.cancelAndJoin()
                } catch (error: Throwable) {
                    if (failure == null) failure = error else failure.addSuppressed(error)
                }
            }
            if (failure != null) throw failure
        }
    }

    suspend fun close() {
        var primary: Throwable? = null
        for (entry in active.asReversed()) {
            try {
                entry.close()
            } catch (error: Throwable) {
                if (primary == null) primary = error else primary.addSuppressed(error)
            }
        }
        if (primary != null) throw primary
    }

    companion object {
        suspend fun open(
            context: Context,
            launch: WorkerLaunch,
            workerScope: CoroutineScope,
            requests: List<ExtensionRequest>,
            registry: ExtensionFactoryRegistry = ExtensionFactoryRegistry.getInstance(context),
        ): WorkerExtensions {
            val seen = HashSet<ExtensionKey>(requests.size)
            val opened = mutableListOf<Active>()
            try {
                for (request in requests) {
                    require(seen.add(request.key)) {
                        "Duplicate extension request: ${request.key.value}"
                    }
                    val factory = if (request.optional) {
                        registry.find(request.key) ?: continue
                    } else {
                        registry.get(request.key)
                    }
                    val extensionScope = CoroutineScope(
                        workerScope.coroutineContext +
                            SupervisorJob(workerScope.coroutineContext.job),
                    )
                    val environment = ExtensionEnvironment(
                        context,
                        launch,
                        extensionScope,
                        request.key,
                    )
                    val extension = try {
                        factory.instantiate(request.arguments, environment).also { it.bound() }
                    } catch (error: Throwable) {
                        withContext(NonCancellable) {
                            runCatching { extensionScope.coroutineContext.job.cancelAndJoin() }
                                .onFailure { error.addSuppressed(it) }
                        }
                        throw error
                    }
                    opened += Active(extension, extensionScope)
                }
            } catch (failure: Throwable) {
                withContext(NonCancellable) {
                    for (entry in opened.asReversed()) {
                        try {
                            entry.close()
                        } catch (closeError: Throwable) {
                            failure.addSuppressed(closeError)
                        }
                    }
                }
                throw failure
            }
            return WorkerExtensions(opened)
        }
    }
}
