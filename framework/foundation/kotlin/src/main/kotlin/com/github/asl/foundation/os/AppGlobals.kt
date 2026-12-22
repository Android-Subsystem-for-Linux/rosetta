package com.github.asl.foundation.os

import android.annotation.SuppressLint
import android.app.Application
import android.os.Build
import android.util.Log
import android.view.inspector.WindowInspector
import androidx.annotation.RequiresApi
import java.lang.ref.PhantomReference
import java.lang.ref.Reference
import java.lang.ref.ReferenceQueue
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.coroutines.resume
import kotlin.coroutines.suspendCoroutine
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.yield

/**
 * Shared process-wide globals: the process [Application] instance and the shared [Cleaner] for
 * native handle reclamation.
 *
 * [cleaner] delegates to [android.system.SystemCleaner.cleaner] on API 33+ (zero extra threads),
 * and on API 29-32 drains a [ReferenceQueue] on [Dispatchers.IO] woken by a finalizable GC
 * sentinel so no dedicated thread blocks in `ReferenceQueue.remove()`.
 */
object AppGlobals {
    private const val TAG = "AppGlobals"

    fun interface Cleanable {
        fun clean()
    }

    interface Cleaner {
        fun register(obj: Any, action: Runnable): Cleanable
    }

    val application: Application by lazy(LazyThreadSafetyMode.PUBLICATION) {
        resolveApplication()
    }

    val cleaner: Cleaner by lazy {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            Api33Cleaner.create()
        } else {
            FallbackCleaner()
        }
    }

    @SuppressLint("PrivateApi", "DiscouragedPrivateApi")
    private fun resolveApplication(): Application {
        val fromWindow = WindowInspector.getGlobalWindowViews()
            .firstOrNull()
            ?.context
            ?.applicationContext as? Application
        val resolved = fromWindow ?: Class.forName("android.app.ActivityThread")
            .getMethod("currentApplication")
            .invoke(null) as? Application
        return checkNotNull(resolved) {
            "Application is not yet initialized in this process"
        }
    }

    @RequiresApi(Build.VERSION_CODES.TIRAMISU)
    private object Api33Cleaner {
        fun create(): Cleaner {
            val delegate = android.system.SystemCleaner.cleaner()
            return object : Cleaner {
                override fun register(obj: Any, action: Runnable): Cleanable {
                    val cleanable = delegate.register(obj, action)
                    return Cleanable { cleanable.clean() }
                }
            }
        }
    }

    internal class FallbackCleaner : Cleaner {
        private val queue = ReferenceQueue<Any>()
        private val active = ConcurrentHashMap.newKeySet<CleanableRef>()
        private val armed = AtomicBoolean(false)
        private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

        internal val isArmedForTest: Boolean
            get() = armed.get()

        internal val activeCountForTest: Int
            get() = active.size

        override fun register(obj: Any, action: Runnable): Cleanable {
            val ref = CleanableRef(obj, queue, active, action)
            active.add(ref)
            ensureArmed()
            return ref
        }

        private fun ensureArmed() {
            if (armed.compareAndSet(false, true)) {
                scope.launch { drainLoop() }
            }
        }

        private suspend fun drainLoop() {
            while (true) {
                if (drainQueue() == 0 && active.isNotEmpty()) {
                    awaitGc()
                    if (drainQueue() == 0 && active.isNotEmpty()) {
                        // Yield once to let ReferenceQueueDaemon catch up with FinalizerDaemon.
                        yield()
                        drainQueue()
                    }
                }
                if (active.isEmpty()) {
                    armed.set(false)
                    if (active.isEmpty() || !armed.compareAndSet(false, true)) {
                        break
                    }
                }
            }
        }

        private fun drainQueue(): Int {
            var count = 0
            while (true) {
                val ref = queue.poll() ?: break
                if (ref is CleanableRef) {
                    ref.clean()
                    count++
                }
            }
            return count
        }

        private suspend fun awaitGc() {
            suspendCoroutine { cont ->
                armSentinel { cont.resume(Unit) }
            }
        }

        // Non-inline so the coroutine state machine never retains a strong reference to GcSentinel.
        private fun armSentinel(onGc: () -> Unit) {
            Reference.reachabilityFence(GcSentinel(onGc))
        }

        private class CleanableRef(
            target: Any,
            queue: ReferenceQueue<Any>,
            private val active: MutableSet<CleanableRef>,
            private val action: Runnable,
        ) : PhantomReference<Any>(target, queue),
            Cleanable {
            private val cleaned = AtomicBoolean(false)

            override fun clean() {
                active.remove(this)
                clear()
                if (cleaned.compareAndSet(false, true)) {
                    try {
                        action.run()
                    } catch (t: Throwable) {
                        Log.w(TAG, "Cleaner action failed", t)
                    }
                }
            }
        }

        private open class GcSentinel(private val onGc: () -> Unit) {
            private val fired = AtomicBoolean(false)

            // Invoked by ART/JVM finalizer as the GC wakeup trigger; kept via consumer-rules.pro.
            @Suppress("UnusedPrivateFunction")
            protected fun finalize() {
                if (fired.compareAndSet(false, true)) {
                    onGc()
                }
            }
        }
    }
}
