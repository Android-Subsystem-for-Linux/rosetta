package com.github.rosetta.binder

import android.os.IBinder
import android.os.RemoteException

/**
 * Reference-counted [IBinder.DeathRecipient] table multiplexing many logical entries onto one
 * death link per remote [IBinder].
 */
internal class BinderDeathTracker<T : Any>(private val onDied: (List<T>) -> Unit) {
    private class Watch<T : Any>(val target: IBinder, onTargetDied: (IBinder, Watch<T>) -> Unit) {
        val items = HashSet<T>()
        val recipient = IBinder.DeathRecipient { onTargetDied(target, this) }
    }

    private val lock = Any()
    private val watches = HashMap<IBinder, Watch<T>>()

    @Throws(RemoteException::class)
    fun register(target: IBinder, item: T, onRegistered: (() -> Unit)? = null) {
        synchronized(lock) {
            val existing = watches[target]
            if (existing != null) {
                existing.items.add(item)
                onRegistered?.invoke()
                return
            }
            val created = Watch(target, ::handleTargetDied)
            target.linkToDeath(created.recipient, 0)
            created.items.add(item)
            watches[target] = created
            onRegistered?.invoke()
        }
    }

    fun unregister(target: IBinder, item: T) {
        synchronized(lock) {
            val watch = watches[target] ?: return
            watch.items.remove(item)
            if (watch.items.isEmpty()) {
                watches.remove(target)
                unlinkQuietly(target, watch.recipient)
            }
        }
    }

    private fun handleTargetDied(target: IBinder, watch: Watch<T>) {
        val snapshot = synchronized(lock) {
            if (watches[target] !== watch) return
            watches.remove(target)
            watch.items.toList().also { watch.items.clear() }
        }
        onDied(snapshot)
    }

    companion object {
        fun unlinkQuietly(target: IBinder, recipient: IBinder.DeathRecipient) {
            try {
                target.unlinkToDeath(recipient, 0)
            } catch (_: NoSuchElementException) {
                // Already unlinked.
            }
        }
    }
}
