package com.github.asl.binder.discovery

import android.os.IBinder
import android.os.Parcel
import android.os.RemoteException
import java.io.FileDescriptor
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class DiscoveryStoreTest {
    private class FakeBinder(private val descriptor: String) : IBinder {
        private var alive = true
        private val recipients = mutableListOf<IBinder.DeathRecipient>()

        val deathLinkCount: Int get() = recipients.size

        fun kill() {
            alive = false
            val fired = recipients.toList()
            recipients.clear()
            fired.forEach { it.binderDied() }
        }

        override fun getInterfaceDescriptor(): String = descriptor

        override fun pingBinder(): Boolean = alive

        override fun isBinderAlive(): Boolean = alive

        override fun queryLocalInterface(descriptor: String) = null

        override fun dump(fd: FileDescriptor, args: Array<out String>?) = Unit

        override fun dumpAsync(fd: FileDescriptor, args: Array<out String>?) = Unit

        override fun transact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean = false

        override fun linkToDeath(recipient: IBinder.DeathRecipient, flags: Int) {
            if (!alive) throw RemoteException("dead")
            recipients += recipient
        }

        override fun unlinkToDeath(recipient: IBinder.DeathRecipient, flags: Int): Boolean =
            recipients.remove(recipient)
    }

    @Test
    fun preservesLocalAndRemoteOrderRejectsMismatchAndEvictsDead() {
        val store = DiscoveryStore(selfPid = 100, selfEpoch = 1L)
        val first = FakeBinder("com.example.Display")
        val second = FakeBinder("com.example.Display")
        val wrong = FakeBinder("com.example.Other")

        assertNull(store.latestAlive("display"))
        val seq1 = store.publishLocal("display", "com.example.Display", first)
        assertSame(first, store.latestAlive("display"))

        assertThrows(IllegalArgumentException::class.java) {
            store.publishLocal("display", "com.example.Other", wrong)
        }

        // Activity recreation: replacement registers before original closes.
        val seq2 = store.publishLocal("display", "com.example.Display", second)
        assertSame(second, store.latestAlive("display"))
        assertEquals(3L, store.unpublishLocal("display", seq1))
        assertSame(second, store.latestAlive("display"))
        assertNull(store.unpublishLocal("display", seq1))

        val snapshot = store.snapshotLocal()
        assertEquals(3L, snapshot.snapshotSeq)
        assertEquals(listOf(seq2), snapshot.entries.map { it.instanceSeq })

        // Remote incompatible descriptor is rejected without disturbing existing entry.
        val remotePeer = DiscoveryStore.PeerId(pid = 200, epoch = 2L)
        store.onRemotePublished(remotePeer, 1L, "display", "com.example.Other", wrong)
        assertSame(second, store.latestAlive("display"))
        assertEquals(0, wrong.deathLinkCount)

        // Unpublish local, then publish remote entries and verify DeathHandle cleanup.
        store.unpublishLocal("display", seq2)
        assertNull(store.latestAlive("display"))

        val remoteA = FakeBinder("com.example.Display")
        val remoteB = FakeBinder("com.example.Display")
        store.onRemotePublished(remotePeer, 1L, "display", "com.example.Display", remoteA)
        store.onRemotePublished(remotePeer, 2L, "display", "com.example.Display", remoteB)
        assertSame(remoteB, store.latestAlive("display"))
        assertEquals(1, remoteA.deathLinkCount)
        assertEquals(1, remoteB.deathLinkCount)

        remoteB.kill()
        assertSame(remoteA, store.latestAlive("display"))
        assertEquals(0, remoteB.deathLinkCount)

        assertTrue(store.evictRemote("display", remoteA))
        assertNull(store.latestAlive("display"))
        assertEquals(0, remoteA.deathLinkCount)

        // Local entries are never evicted by evictRemote.
        store.publishLocal("display", "com.example.Display", first)
        assertFalse(store.evictRemote("display", first))
        assertSame(first, store.latestAlive("display"))

        store.close()
        assertNull(store.latestAlive("display"))
        assertThrows(IllegalStateException::class.java) {
            store.publishLocal("display", "com.example.Display", second)
        }
    }

    @Test
    fun outOfOrderSnapshotKeepsAscendingSeqAndPreventsZombieResurrection() {
        val store = DiscoveryStore(selfPid = 100, selfEpoch = 1L)
        val peer = DiscoveryStore.PeerId(pid = 200, epoch = 2L)
        val oldActivity = FakeBinder("com.example.Display")
        val newActivity = FakeBinder("com.example.Display")

        // Cold query in flight; PUBLISHED(2) arrives before snapshot(1, [oldActivity]).
        val queryId = store.beginQuery()
        store.onRemotePublished(peer, 2L, "display", "com.example.Display", newActivity)
        store.applySnapshot(
            queryId = queryId,
            peer = peer,
            snapshotSeq = 1L,
            entries = listOf(
                DiscoveryStore.PublishedEntry("display", "com.example.Display", oldActivity, 1L),
            ),
        )
        // Ascending seq order keeps newActivity ahead of oldActivity even though old arrived last.
        assertSame(newActivity, store.latestAlive("display"))

        // Duplicate delivery of existing key must not attach duplicate DeathHandles.
        val queryId2 = store.beginQuery()
        store.applySnapshot(
            queryId = queryId2,
            peer = peer,
            snapshotSeq = 2L,
            entries = listOf(
                DiscoveryStore.PublishedEntry("display", "com.example.Display", oldActivity, 1L),
                DiscoveryStore.PublishedEntry("display", "com.example.Display", newActivity, 2L),
            ),
        )
        assertEquals(1, oldActivity.deathLinkCount)
        assertEquals(1, newActivity.deathLinkCount)
        assertSame(newActivity, store.latestAlive("display"))

        // Unpublish arrives before stale snapshot: tombstone prevents zombie resurrection.
        val queryId3 = store.beginQuery()
        store.onRemoteUnpublished(peer, unpublishSeq = 4L, instanceSeq = 2L, name = "display")
        store.applySnapshot(
            queryId = queryId3,
            peer = peer,
            snapshotSeq = 3L,
            entries = listOf(
                DiscoveryStore.PublishedEntry("display", "com.example.Display", oldActivity, 1L),
                DiscoveryStore.PublishedEntry("display", "com.example.Display", newActivity, 2L),
            ),
        )
        assertSame(oldActivity, store.latestAlive("display"))
        assertEquals(0, newActivity.deathLinkCount)

        // After query ends, late applySnapshot with closed queryId is ignored atomically.
        store.endQuery(queryId)
        store.endQuery(queryId2)
        store.endQuery(queryId3)
        store.applySnapshot(
            queryId = queryId3,
            peer = peer,
            snapshotSeq = 5L,
            entries = listOf(
                DiscoveryStore.PublishedEntry("display", "com.example.Display", newActivity, 2L),
            ),
        )
        assertSame(oldActivity, store.latestAlive("display"))

        // Empty snapshot reconciles missed UNPUBLISHED across all buckets.
        val queryId4 = store.beginQuery()
        store.applySnapshot(
            queryId = queryId4,
            peer = peer,
            snapshotSeq = 6L,
            entries = emptyList(),
        )
        store.endQuery(queryId4)
        assertNull(store.latestAlive("display"))
        assertEquals(0, oldActivity.deathLinkCount)
    }

    @Test
    fun deadPeerReuseWithNewEpochIsAcceptedAfterDeathEviction() {
        val store = DiscoveryStore(selfPid = 100, selfEpoch = 1L)
        val firstIncarnation = DiscoveryStore.PeerId(pid = 200, epoch = 10L)
        val reusedPid = DiscoveryStore.PeerId(pid = 200, epoch = 20L)
        val deadBinder = FakeBinder("com.example.Display")
        val freshBinder = FakeBinder("com.example.Display")

        store.onRemotePublished(firstIncarnation, 5L, "display", "com.example.Display", deadBinder)
        deadBinder.kill()
        assertNull(store.latestAlive("display"))

        // Same Linux PID restarted with a fresh epoch starts seq at 1 and is accepted.
        store.onRemotePublished(reusedPid, 1L, "display", "com.example.Display", freshBinder)
        assertSame(freshBinder, store.latestAlive("display"))
    }

    @Test
    fun prunesPeerStatesOnUnpublishEvictAndEndQuery() {
        val store = DiscoveryStore(selfPid = 100, selfEpoch = 1L)
        val peerA = DiscoveryStore.PeerId(pid = 201, epoch = 11L)
        val peerB = DiscoveryStore.PeerId(pid = 202, epoch = 12L)
        val peerC = DiscoveryStore.PeerId(pid = 203, epoch = 13L)
        val binderA = FakeBinder("com.example.Display")
        val binderB = FakeBinder("com.example.Display")
        val binderC = FakeBinder("com.example.Display")

        store.onRemotePublished(peerA, 1L, "display", "com.example.Display", binderA)
        store.onRemoteUnpublished(peerA, unpublishSeq = 2L, instanceSeq = 1L, name = "display")
        assertEquals(0, store.trackedPeerStateCount())

        store.onRemotePublished(peerB, 1L, "display", "com.example.Display", binderB)
        assertTrue(store.evictRemote("display", binderB))
        assertEquals(0, store.trackedPeerStateCount())

        val queryId = store.beginQuery()
        store.onRemotePublished(peerC, 1L, "display", "com.example.Display", binderC)
        store.onRemoteUnpublished(peerC, unpublishSeq = 2L, instanceSeq = 1L, name = "display")
        // Retained during active query to protect against stale snapshot resurrection.
        assertEquals(1, store.trackedPeerStateCount())
        store.endQuery(queryId)
        assertEquals(0, store.trackedPeerStateCount())
    }
}
