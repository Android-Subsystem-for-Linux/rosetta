package com.github.rosetta.binder

import android.os.IBinder
import android.os.RemoteException
import java.util.concurrent.ConcurrentHashMap

/**
 * Thread-safe registry of remote `@BinderService` callbacks keyed by their underlying [IBinder].
 * Automatically removes dead callbacks via [IBinder.linkToDeath].
 */
class BinderCallbackRegistry<T : Any> {
    private class Entry<T : Any>(
        val binder: IBinder,
        val callback: T,
        onDied: (Entry<T>) -> Unit,
    ) {
        val death = IBinder.DeathRecipient { onDied(this) }
    }

    private val entries = ConcurrentHashMap<IBinder, Entry<T>>()

    fun register(callback: T): Boolean {
        val binder = BinderRpc.binderOf(callback)
        var registered = false
        entries.compute(binder) { _, previous ->
            if (previous != null) {
                BinderDeathTracker.unlinkQuietly(binder, previous.death)
            }
            val map = entries
            val entry = Entry(binder, callback) { dead -> map.remove(dead.binder, dead) }
            try {
                binder.linkToDeath(entry.death, 0)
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
            BinderDeathTracker.unlinkQuietly(binder, entry.death)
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
                            BinderDeathTracker.unlinkQuietly(entry.binder, entry.death)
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
                BinderDeathTracker.unlinkQuietly(binder, entry.death)
                null
            }
        }
    }
}
