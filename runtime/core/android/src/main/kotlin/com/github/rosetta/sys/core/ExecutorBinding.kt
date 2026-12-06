package com.github.rosetta.sys.core

import com.github.rosetta.proto.hosted.ExecutorReady
import com.github.rosetta.worker.parcel.WorkerRef

/** An attached executor of a Sentry: its Worker identity, endpoint, and attach receipt. */
class ExecutorBinding(val worker: WorkerRef, val service: IExecutor, val ready: ExecutorReady) {
    val id get() = worker.id
}
