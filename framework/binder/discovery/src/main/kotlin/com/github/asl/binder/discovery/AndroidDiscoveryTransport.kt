package com.github.asl.binder.discovery

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.Binder
import android.os.Bundle
import android.os.IBinder
import android.os.Process
import android.os.RemoteException
import android.util.Log
import androidx.core.content.ContextCompat
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.foundation.os.QueuedWork
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.asExecutor

/**
 * Same-UID broadcast transport backed by `RECEIVER_NOT_EXPORTED` dynamic receivers on
 * [QueuedWork.handler] and asynchronous `goAsync()` snapshot delivery on [Dispatchers.IO].
 */
internal class AndroidDiscoveryTransport(
    private val selfEpoch: Long,
    private val queryBarrierTimeout: Duration = QUERY_BARRIER_TIMEOUT,
) : DiscoveryTransport {
    private val ioExecutor = Dispatchers.IO.asExecutor()
    private val actionPrefix = "${ProcessContext.application.packageName}.binder.discovery"
    private val actionQuery = "$actionPrefix.QUERY"
    private val actionPublished = "$actionPrefix.PUBLISHED"
    private val actionUnpublished = "$actionPrefix.UNPUBLISHED"

    override fun registerPublisher(onQuery: () -> DiscoveryStore.LocalSnapshot): AutoCloseable {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                if (intent.action != actionQuery) return
                val payload = intent.getBundleExtra(EXTRA_PAYLOAD) ?: return
                val requesterEpoch = payload.getLong(KEY_REQUESTER_EPOCH, 0L)
                if (requesterEpoch == 0L || requesterEpoch == selfEpoch) return
                val replyBinder = payload.getBinder(KEY_REPLY_BINDER) ?: return
                val snapshot = onQuery()
                if (snapshot.snapshotSeq <= 0L) return
                val pending = goAsync()
                ioExecutor.execute { deliverSnapshot(replyBinder, snapshot, pending) }
            }
        }
        return registerNotExported(receiver, IntentFilter(actionQuery))
    }

    override fun registerSubscriber(
        listener: DiscoveryTransport.SubscriberListener,
    ): AutoCloseable {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                val payload = intent.getBundleExtra(EXTRA_PAYLOAD) ?: return
                val ownerPid = payload.getInt(KEY_OWNER_PID, 0)
                val ownerEpoch = payload.getLong(KEY_OWNER_EPOCH, 0L)
                val seq = payload.getLong(KEY_SEQ, 0L)
                val name = payload.getString(KEY_NAME) ?: return
                if (ownerEpoch == 0L || ownerEpoch == selfEpoch || seq <= 0L) return
                val peer = DiscoveryStore.PeerId(ownerPid, ownerEpoch)
                when (intent.action) {
                    actionPublished -> {
                        val descriptor = payload.getString(KEY_DESCRIPTOR) ?: return
                        val binder = payload.getBinder(KEY_BINDER) ?: return
                        listener.onPublished(peer, seq, name, descriptor, binder)
                    }

                    actionUnpublished -> {
                        val instanceSeq = payload.getLong(KEY_INSTANCE_SEQ, 0L)
                        if (instanceSeq > 0L) {
                            listener.onUnpublished(peer, seq, instanceSeq, name)
                        }
                    }
                }
            }
        }
        val filter = IntentFilter().apply {
            addAction(actionPublished)
            addAction(actionUnpublished)
        }
        return registerNotExported(receiver, filter)
    }

    override fun broadcastPublished(
        peer: DiscoveryStore.PeerId,
        instanceSeq: Long,
        name: String,
        descriptor: String,
        binder: IBinder,
    ) {
        val intent = baseIntent(actionPublished).putExtra(
            EXTRA_PAYLOAD,
            Bundle().apply {
                putInt(KEY_OWNER_PID, peer.pid)
                putLong(KEY_OWNER_EPOCH, peer.epoch)
                putLong(KEY_SEQ, instanceSeq)
                putString(KEY_NAME, name)
                putString(KEY_DESCRIPTOR, descriptor)
                putBinder(KEY_BINDER, binder)
            },
        )
        ProcessContext.application.sendBroadcast(intent)
    }

    override fun broadcastUnpublished(
        peer: DiscoveryStore.PeerId,
        unpublishSeq: Long,
        instanceSeq: Long,
        name: String,
    ) {
        val intent = baseIntent(actionUnpublished).putExtra(
            EXTRA_PAYLOAD,
            Bundle().apply {
                putInt(KEY_OWNER_PID, peer.pid)
                putLong(KEY_OWNER_EPOCH, peer.epoch)
                putLong(KEY_SEQ, unpublishSeq)
                putLong(KEY_INSTANCE_SEQ, instanceSeq)
                putString(KEY_NAME, name)
            },
        )
        ProcessContext.application.sendBroadcast(intent)
    }

    override fun sendQuery(
        requesterEpoch: Long,
        receiver: DiscoveryTransport.SnapshotReceiver,
        onComplete: () -> Unit,
    ) {
        val finished = AtomicBoolean(false)
        var timeoutRunnable: Runnable? = null

        fun finishOnce() {
            if (!finished.compareAndSet(false, true)) return
            timeoutRunnable?.let(QueuedWork.handler::removeCallbacks)
            onComplete()
        }
        val runnable = Runnable { finishOnce() }
        timeoutRunnable = runnable
        QueuedWork.handler.postDelayed(runnable, queryBarrierTimeout.inWholeMilliseconds)

        val replyBinder = DiscoverySnapshotSinkBinder.asBinder(
            object : DiscoverySnapshotSink {
                override fun deliver(
                    ownerPid: Int,
                    ownerEpoch: Long,
                    snapshotSeq: Long,
                    names: List<String>,
                    descriptors: List<String>,
                    instanceSeqs: List<Long>,
                    binders: List<IBinder>,
                ) {
                    if (Binder.getCallingUid() != Process.myUid()) return
                    if (finished.get()) return
                    if (ownerEpoch == 0L || ownerEpoch == selfEpoch || snapshotSeq <= 0L) return
                    val size = names.size
                    if (descriptors.size != size ||
                        instanceSeqs.size != size ||
                        binders.size != size
                    ) {
                        return
                    }
                    val entries = List(size) { index ->
                        DiscoveryStore.PublishedEntry(
                            name = names[index],
                            descriptor = descriptors[index],
                            binder = binders[index],
                            instanceSeq = instanceSeqs[index],
                        )
                    }
                    receiver.onSnapshot(
                        DiscoveryStore.PeerId(ownerPid, ownerEpoch),
                        snapshotSeq,
                        entries,
                    )
                }
            },
        )
        val intent = baseIntent(actionQuery).putExtra(
            EXTRA_PAYLOAD,
            Bundle().apply {
                putLong(KEY_REQUESTER_EPOCH, requesterEpoch)
                putBinder(KEY_REPLY_BINDER, replyBinder)
            },
        )
        val resultReceiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                finishOnce()
            }
        }
        var sent = false
        try {
            ProcessContext.application.sendOrderedBroadcast(
                intent,
                null,
                resultReceiver,
                QueuedWork.handler,
                0,
                null,
                null,
            )
            sent = true
        } finally {
            if (!sent) finishOnce()
        }
    }

    // Cross-process query reply boundary: peer may die, freeze, or reject a timed-out query.
    @Suppress("TooGenericExceptionCaught")
    private fun deliverSnapshot(
        replyBinder: IBinder,
        snapshot: DiscoveryStore.LocalSnapshot,
        pending: BroadcastReceiver.PendingResult,
    ) {
        try {
            val entries = snapshot.entries
            DiscoverySnapshotSinkBinder.asClient(replyBinder).deliver(
                ownerPid = snapshot.ownerPid,
                ownerEpoch = snapshot.ownerEpoch,
                snapshotSeq = snapshot.snapshotSeq,
                names = entries.map(DiscoveryStore.PublishedEntry::name),
                descriptors = entries.map(DiscoveryStore.PublishedEntry::descriptor),
                instanceSeqs = entries.map(DiscoveryStore.PublishedEntry::instanceSeq),
                binders = entries.map(DiscoveryStore.PublishedEntry::binder),
            )
        } catch (error: RemoteException) {
            Log.w(TAG, "回复端点快照失败", error)
        } catch (error: RuntimeException) {
            Log.w(TAG, "回复端点快照异常", error)
        } finally {
            pending.finish()
        }
    }

    private fun registerNotExported(
        receiver: BroadcastReceiver,
        filter: IntentFilter,
    ): AutoCloseable {
        ContextCompat.registerReceiver(
            ProcessContext.application,
            receiver,
            filter,
            null,
            QueuedWork.handler,
            ContextCompat.RECEIVER_NOT_EXPORTED,
        )
        val closed = AtomicBoolean(false)
        return AutoCloseable {
            if (closed.compareAndSet(false, true)) {
                runCatching { ProcessContext.application.unregisterReceiver(receiver) }.onFailure {}
            }
        }
    }

    private fun baseIntent(action: String): Intent = Intent(action).apply {
        `package` = ProcessContext.application.packageName
        addFlags(Intent.FLAG_RECEIVER_FOREGROUND)
    }

    private companion object {
        const val TAG = "AndroidDiscoveryTransport"
        val QUERY_BARRIER_TIMEOUT = 2.seconds
        const val EXTRA_PAYLOAD = "payload"
        const val KEY_OWNER_PID = "owner_pid"
        const val KEY_OWNER_EPOCH = "owner_epoch"
        const val KEY_SEQ = "seq"
        const val KEY_INSTANCE_SEQ = "instance_seq"
        const val KEY_NAME = "name"
        const val KEY_DESCRIPTOR = "descriptor"
        const val KEY_BINDER = "binder"
        const val KEY_REQUESTER_EPOCH = "requester_epoch"
        const val KEY_REPLY_BINDER = "reply_binder"
    }
}
