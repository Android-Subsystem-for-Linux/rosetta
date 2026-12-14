package com.github.rosetta.binder

import android.os.IBinder
import android.os.RemoteException
import java.util.concurrent.ConcurrentHashMap

/**
 * Thread-safe registry of remote `@BinderService` callbacks keyed by their underlying [IBinder].
 * Automatically removes dead callbacks via [IBinder.linkToDeath].
 */
class BinderCallbackRegistry<T : Any> {
    private inner class Entry(val binder: IBinder, val callback: T) {
        val death = IBinder.DeathRecipient { entries.remove(binder, this) }
    }

    private val entries = ConcurrentHashMap<IBinder, Entry>()

    fun register(callback: T): Boolean {
        val binder = BinderRpc.binderOf(callback)
        val entry = Entry(binder, callback)
        val previous = entries.put(binder, entry)
        if (previous != null) {
            unlinkQuietly(binder, previous.death)
        }
        try {
            binder.linkToDeath(entry.death, 0)
        } catch (_: RemoteException) {
            entries.remove(binder, entry)
            return false
        }
        return true
    }

    fun unregister(callback: T): Boolean {
        val binder = BinderRpc.binderOrNull(callback) ?: return false
        val removed = entries.remove(binder) ?: return false
        unlinkQuietly(binder, removed.death)
        return true
    }

    fun broadcast(deliver: (T) -> Unit) {
        for (entry in entries.values) {
            try {
                deliver(entry.callback)
            } catch (_: RemoteException) {
                if (!entry.binder.isBinderAlive && entries.remove(entry.binder, entry)) {
                    unlinkQuietly(entry.binder, entry.death)
                }
            }
        }
    }

    fun clear() {
        val snapshot = entries.values.toList()
        entries.clear()
        for (entry in snapshot) {
            unlinkQuietly(entry.binder, entry.death)
        }
    }

    private fun unlinkQuietly(binder: IBinder, death: IBinder.DeathRecipient) {
        try {
            binder.unlinkToDeath(death, 0)
        } catch (_: NoSuchElementException) {
            // Already unlinked.
        }
    }
}
