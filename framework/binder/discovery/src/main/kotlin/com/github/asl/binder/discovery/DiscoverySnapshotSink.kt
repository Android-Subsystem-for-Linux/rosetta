package com.github.asl.binder.discovery

import android.os.IBinder
import com.github.asl.binder.annotations.BinderService

/**
 * Synchronous callback carried inside `ACTION_QUERY` broadcasts so each active publisher delivers
 * its current snapshot before finishing the ordered broadcast barrier.
 */
@BinderService
internal interface DiscoverySnapshotSink {
    fun deliver(
        ownerPid: Int,
        ownerEpoch: Long,
        snapshotSeq: Long,
        names: List<String>,
        descriptors: List<String>,
        instanceSeqs: List<Long>,
        binders: List<IBinder>,
    )
}
