package com.github.asl.binder.discovery

import android.os.IBinder
import android.os.RemoteException
import android.util.Log
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Process-local and cross-process endpoint table with per-peer sequence reconciliation.
 *
 * Keeps entries from the same peer strictly sorted by ascending `instanceSeq` (preserving Activity
 * recreation order even under out-of-order snapshot delivery), rejects mismatched wire descriptors
 * without triggering cross-process IPC, and evicts dead remote contributors via [DeathHandle].
 */
internal class DiscoveryStore(private val selfPid: Int, private val selfEpoch: Long) {
    data class PeerId(val pid: Int, val epoch: Long)

    data class EntryKey(val peer: PeerId, val instanceSeq: Long)

    data class PublishedEntry(
        val name: String,
        val descriptor: String,
        val binder: IBinder,
        val instanceSeq: Long,
    )

    data class LocalSnapshot(
        val ownerPid: Int,
        val ownerEpoch: Long,
        val snapshotSeq: Long,
        val entries: List<PublishedEntry>,
    )

    private class Entry(
        val key: EntryKey,
        val name: String,
        val descriptor: String,
        val binder: IBinder,
        val death: DeathHandle?,
    )

    private class PeerState(
        var reconciledSeq: Long = 0L,
        val tombstones: MutableMap<Long, Long> = HashMap(),
    )

    private val lock = Any()
    private val selfPeer = PeerId(selfPid, selfEpoch)
    private val endpoints = HashMap<String, ArrayList<Entry>>()
    private val peerStates = HashMap<PeerId, PeerState>()
    private val recentReconciledSeq = object : LinkedHashMap<PeerId, Long>(16, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<PeerId, Long>): Boolean =
            size > MAX_RECENT_RECONCILED_PEERS
    }
    private val activeQueryIds = HashSet<Long>()
    private val _revision = MutableStateFlow(0L)
    private var nextQueryId = 0L
    private var localSeq = 0L
    private var closed = false

    val revision: StateFlow<Long> = _revision.asStateFlow()

    fun publishLocal(name: String, descriptor: String, binder: IBinder): Long {
        require(name.isNotBlank()) { "端点名称不能为空" }
        require(descriptor.isNotBlank()) { "端点 $name 缺少 Binder 接口描述符" }
        synchronized(lock) {
            check(!closed) { "BinderDiscovery 已关闭" }
            endpoints[name]?.let { existing ->
                sweepDeadLocked(name, existing)
                val existingDescriptor = existing.firstOrNull()?.descriptor
                if (existingDescriptor != null && existingDescriptor != descriptor) {
                    throw IllegalArgumentException(
                        "端点 $name 接口不匹配: 已注册 $existingDescriptor，收到 $descriptor",
                    )
                }
            }
            val bucket = endpoints.getOrPut(name) { ArrayList() }
            val seq = ++localSeq
            insertOrderedLocked(
                bucket,
                Entry(EntryKey(selfPeer, seq), name, descriptor, binder, death = null),
            )
            _revision.value += 1
            return seq
        }
    }

    fun unpublishLocal(name: String, instanceSeq: Long): Long? = synchronized(lock) {
        val bucket = endpoints[name] ?: return null
        val key = EntryKey(selfPeer, instanceSeq)
        val index = bucket.indexOfFirst { it.key == key }
        if (index < 0) return null
        bucket.removeAt(index)
        if (bucket.isEmpty()) endpoints.remove(name)
        val seq = ++localSeq
        _revision.value += 1
        seq
    }

    fun snapshotLocal(): LocalSnapshot = synchronized(lock) {
        val entries = ArrayList<PublishedEntry>()
        for (bucket in endpoints.values) {
            for (entry in bucket) {
                if (entry.key.peer == selfPeer) {
                    entries.add(
                        PublishedEntry(
                            name = entry.name,
                            descriptor = entry.descriptor,
                            binder = entry.binder,
                            instanceSeq = entry.key.instanceSeq,
                        ),
                    )
                }
            }
        }
        entries.sortBy(PublishedEntry::instanceSeq)
        LocalSnapshot(selfPid, selfEpoch, localSeq, entries)
    }

    fun beginQuery(): Long = synchronized(lock) {
        val id = ++nextQueryId
        activeQueryIds.add(id)
        id
    }

    fun endQuery(queryId: Long) {
        synchronized(lock) {
            if (!activeQueryIds.remove(queryId)) return
            if (activeQueryIds.isEmpty()) {
                val iter = peerStates.entries.iterator()
                while (iter.hasNext()) {
                    val (peer, state) = iter.next()
                    state.tombstones.clear()
                    if (!hasAnyEntriesLocked(peer)) {
                        rememberReconciledLocked(peer, state.reconciledSeq)
                        iter.remove()
                    }
                }
            }
        }
    }

    fun onRemotePublished(
        peer: PeerId,
        instanceSeq: Long,
        name: String,
        descriptor: String,
        binder: IBinder,
    ) {
        if (peer.epoch == selfEpoch || peer.epoch == 0L || instanceSeq <= 0L) return
        if (name.isBlank() || descriptor.isBlank()) return
        synchronized(lock) {
            if (closed) return
            val state = peerStateLocked(peer)
            if (instanceSeq <= state.reconciledSeq || instanceSeq in state.tombstones) return
            if (addRemoteEntryLocked(peer, instanceSeq, name, descriptor, binder)) {
                _revision.value += 1
            } else {
                prunePeerLocked(peer)
            }
        }
    }

    fun onRemoteUnpublished(peer: PeerId, unpublishSeq: Long, instanceSeq: Long, name: String) {
        if (peer.epoch == selfEpoch || peer.epoch == 0L) return
        if (unpublishSeq <= 0L || instanceSeq <= 0L || name.isBlank()) return
        synchronized(lock) {
            if (closed) return
            if (activeQueryIds.isNotEmpty()) {
                val state = peerStateLocked(peer)
                if (unpublishSeq > state.reconciledSeq) {
                    state.tombstones[instanceSeq] = unpublishSeq
                }
            }
            if (removeEntryLocked(name, EntryKey(peer, instanceSeq))) {
                _revision.value += 1
            }
            prunePeerLocked(peer)
        }
    }

    fun applySnapshot(
        queryId: Long,
        peer: PeerId,
        snapshotSeq: Long,
        entries: List<PublishedEntry>,
    ) {
        if (peer.epoch == selfEpoch || peer.epoch == 0L || snapshotSeq <= 0L) return
        synchronized(lock) {
            if (closed || queryId !in activeQueryIds) return
            val state = peerStateLocked(peer)
            if (snapshotSeq <= state.reconciledSeq) return
            var changed = reconcileStaleEntriesLocked(peer, snapshotSeq, entries)
            for (item in entries.sortedBy(PublishedEntry::instanceSeq)) {
                if (item.instanceSeq <= 0L || item.name.isBlank() || item.descriptor.isBlank()) {
                    continue
                }
                if (item.instanceSeq in state.tombstones) continue
                if (addRemoteEntryLocked(
                        peer = peer,
                        instanceSeq = item.instanceSeq,
                        name = item.name,
                        descriptor = item.descriptor,
                        binder = item.binder,
                    )
                ) {
                    changed = true
                }
            }
            state.reconciledSeq = snapshotSeq
            state.tombstones.entries.removeAll { it.value <= snapshotSeq }
            if (changed) _revision.value += 1
        }
    }

    fun evictRemote(name: String, binder: IBinder): Boolean = synchronized(lock) {
        val bucket = endpoints[name] ?: return false
        val index = bucket.indexOfFirst { it.key.peer != selfPeer && it.binder == binder }
        if (index < 0) return false
        val removed = bucket.removeAt(index)
        removed.death?.close()
        if (bucket.isEmpty()) endpoints.remove(name)
        prunePeerLocked(removed.key.peer)
        _revision.value += 1
        true
    }

    fun latestAlive(name: String): IBinder? = synchronized(lock) {
        val bucket = endpoints[name] ?: return null
        if (sweepDeadLocked(name, bucket)) _revision.value += 1
        bucket.lastOrNull()?.binder
    }

    fun close() {
        synchronized(lock) {
            if (closed) return
            closed = true
            for (bucket in endpoints.values) {
                for (entry in bucket) {
                    entry.death?.close()
                }
            }
            endpoints.clear()
            peerStates.clear()
            recentReconciledSeq.clear()
            activeQueryIds.clear()
            _revision.value += 1
        }
    }

    private fun reconcileStaleEntriesLocked(
        peer: PeerId,
        snapshotSeq: Long,
        entries: List<PublishedEntry>,
    ): Boolean {
        val presentKeys = entries.mapTo(HashSet(entries.size)) { EntryKey(peer, it.instanceSeq) }
        var changed = false
        val mapIter = endpoints.entries.iterator()
        while (mapIter.hasNext()) {
            val bucket = mapIter.next().value
            val iter = bucket.iterator()
            while (iter.hasNext()) {
                val entry = iter.next()
                if (entry.key.peer == peer &&
                    entry.key.instanceSeq <= snapshotSeq &&
                    entry.key !in presentKeys
                ) {
                    iter.remove()
                    entry.death?.close()
                    changed = true
                }
            }
            if (bucket.isEmpty()) mapIter.remove()
        }
        return changed
    }

    private fun addRemoteEntryLocked(
        peer: PeerId,
        instanceSeq: Long,
        name: String,
        descriptor: String,
        binder: IBinder,
    ): Boolean {
        val key = EntryKey(peer, instanceSeq)
        endpoints[name]?.let { existing ->
            sweepDeadLocked(name, existing)
            if (existing.any { it.key == key }) return false
            val existingDescriptor = existing.firstOrNull()?.descriptor
            if (existingDescriptor != null && existingDescriptor != descriptor) {
                Log.w(
                    TAG,
                    "忽略冲突端点 $name: 已注册 $existingDescriptor，收到 $descriptor (pid=${peer.pid})",
                )
                return false
            }
        }
        if (!binder.isBinderAlive) return false
        val death = try {
            binder.linkDeathHandle { onEntryDied(name, key) }
        } catch (_: RemoteException) {
            return false
        }
        val bucket = endpoints.getOrPut(name) { ArrayList() }
        insertOrderedLocked(bucket, Entry(key, name, descriptor, binder, death))
        return true
    }

    private fun insertOrderedLocked(bucket: ArrayList<Entry>, entry: Entry) {
        val insertIndex = bucket.indexOfFirst {
            it.key.peer == entry.key.peer && it.key.instanceSeq > entry.key.instanceSeq
        }
        if (insertIndex >= 0) {
            bucket.add(insertIndex, entry)
        } else {
            bucket.add(entry)
        }
    }

    private fun removeEntryLocked(name: String, key: EntryKey): Boolean {
        val bucket = endpoints[name] ?: return false
        val index = bucket.indexOfFirst { it.key == key }
        if (index < 0) return false
        val removed = bucket.removeAt(index)
        removed.death?.close()
        if (bucket.isEmpty()) endpoints.remove(name)
        return true
    }

    private fun sweepDeadLocked(name: String, bucket: ArrayList<Entry>): Boolean {
        var removedAny = false
        val iter = bucket.iterator()
        while (iter.hasNext()) {
            val entry = iter.next()
            if (entry.key.peer != selfPeer && !entry.binder.isBinderAlive) {
                iter.remove()
                entry.death?.close()
                removedAny = true
            }
        }
        if (bucket.isEmpty()) endpoints.remove(name)
        return removedAny
    }

    private fun onEntryDied(name: String, key: EntryKey) {
        synchronized(lock) {
            if (closed) return
            if (!removeEntryLocked(name, key)) return
            prunePeerLocked(key.peer)
            _revision.value += 1
        }
    }

    internal fun trackedPeerStateCount(): Int = synchronized(lock) { peerStates.size }

    private fun peerStateLocked(peer: PeerId): PeerState = peerStates.getOrPut(peer) {
        PeerState(reconciledSeq = recentReconciledSeq.remove(peer) ?: 0L)
    }

    private fun prunePeerLocked(peer: PeerId) {
        if (activeQueryIds.isNotEmpty() || hasAnyEntriesLocked(peer)) return
        val state = peerStates[peer] ?: return
        if (state.tombstones.isEmpty()) {
            rememberReconciledLocked(peer, state.reconciledSeq)
            peerStates.remove(peer)
        }
    }

    private fun rememberReconciledLocked(peer: PeerId, reconciledSeq: Long) {
        if (reconciledSeq > 0L) {
            recentReconciledSeq[peer] = reconciledSeq
        }
    }

    private fun hasAnyEntriesLocked(peer: PeerId): Boolean =
        endpoints.values.any { bucket -> bucket.any { it.key.peer == peer } }

    private companion object {
        const val TAG = "DiscoveryStore"
        const val MAX_RECENT_RECONCILED_PEERS = 64
    }
}
