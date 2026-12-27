package com.github.asl.binder

import android.os.IBinder
import android.os.RemoteException
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import java.util.concurrent.ConcurrentHashMap

/**
 * Thread-safe registry of remote `@BinderService` callbacks keyed by their underlying [IBinder].
 * Automatically removes dead callbacks via [DeathHandle].
 */
class BinderCallbackRegistry<T : Any> {
    private class Entry<T : Any>(val binder: IBinder, val callback: T) {
        lateinit var death: DeathHandle
    }

    private val entries = ConcurrentHashMap<IBinder, Entry<T>>()

    fun register(callback: T): Boolean {
        val binder = BinderRpc.binderOf(callback)
        var registered = false
        entries.compute(binder) { _, previous ->
            previous?.death?.close()
            val map = entries
            val entry = Entry(binder, callback)
            try {
                entry.death = binder.linkDeathHandle { map.remove(entry.binder, entry) }
                registered = true
                entry
            } catch (_: RemoteException) {
                null
            }
        }
        return registered
    }

    fun unregister(callback: T): Boolean {
        val binder = BinderRpc.binderOrNull(callback) ?: return false
        var removed = false
        entries.computeIfPresent(binder) { _, entry ->
            entry.death.close()
            removed = true
            null
        }
        return removed
    }

    fun broadcast(deliver: (T) -> Unit) {
        for (entry in entries.values) {
            try {
                deliver(entry.callback)
            } catch (_: RemoteException) {
                if (!entry.binder.isBinderAlive) {
                    entries.computeIfPresent(entry.binder) { _, current ->
                        if (current === entry) {
                            entry.death.close()
                            null
                        } else {
                            current
                        }
                    }
                }
            }
        }
    }

    fun clear() {
        for (binder in entries.keys) {
            entries.computeIfPresent(binder) { _, entry ->
                entry.death.close()
                null
            }
        }
    }
}
