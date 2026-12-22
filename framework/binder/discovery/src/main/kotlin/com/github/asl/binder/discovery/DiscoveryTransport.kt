package com.github.asl.binder.discovery

import android.os.IBinder

/** Internal transport seam isolating broadcast delivery for deterministic unit testing. */
internal interface DiscoveryTransport {
    interface SubscriberListener {
        fun onPublished(
            peer: DiscoveryStore.PeerId,
            instanceSeq: Long,
            name: String,
            descriptor: String,
            binder: IBinder,
        )

        fun onUnpublished(
            peer: DiscoveryStore.PeerId,
            unpublishSeq: Long,
            instanceSeq: Long,
            name: String,
        )
    }

    interface SnapshotReceiver {
        fun onSnapshot(
            peer: DiscoveryStore.PeerId,
            snapshotSeq: Long,
            entries: List<DiscoveryStore.PublishedEntry>,
        )
    }

    fun registerPublisher(onQuery: () -> DiscoveryStore.LocalSnapshot): AutoCloseable

    fun registerSubscriber(listener: SubscriberListener): AutoCloseable

    fun broadcastPublished(
        peer: DiscoveryStore.PeerId,
        instanceSeq: Long,
        name: String,
        descriptor: String,
        binder: IBinder,
    )

    fun broadcastUnpublished(
        peer: DiscoveryStore.PeerId,
        unpublishSeq: Long,
        instanceSeq: Long,
        name: String,
    )

    fun sendQuery(requesterEpoch: Long, receiver: SnapshotReceiver, onComplete: () -> Unit)
}
