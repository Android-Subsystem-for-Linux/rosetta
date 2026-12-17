package com.github.asl.process

import android.os.IBinder
import android.os.RemoteException
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Idempotent [AutoCloseable] handle owning a single [IBinder.DeathRecipient] registration.
 *
 * Closing unlinks quietly (ignoring an already-unlinked [NoSuchElementException]) and suppresses
 * late callback delivery if Binder death races with [close].
 */
class DeathHandle private constructor(
    private val binder: IBinder,
    private val recipient: IBinder.DeathRecipient,
    private val closed: AtomicBoolean,
) : AutoCloseable {
    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        try {
            binder.unlinkToDeath(recipient, 0)
        } catch (_: NoSuchElementException) {
            // Already unlinked.
        }
    }

    companion object {
        /**
         * Links [onDied] to this [IBinder] and returns a [DeathHandle] that unlinks it
         * idempotently. Throws [RemoteException] if the remote Binder is already dead.
         */
        @Throws(RemoteException::class)
        fun IBinder.linkDeathHandle(onDied: () -> Unit): DeathHandle {
            val closed = AtomicBoolean(false)
            val recipient = IBinder.DeathRecipient {
                if (closed.compareAndSet(false, true)) onDied()
            }
            linkToDeath(recipient, 0)
            return DeathHandle(this, recipient, closed)
        }
    }
}
