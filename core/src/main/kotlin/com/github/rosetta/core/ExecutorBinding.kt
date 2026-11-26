package com.github.rosetta.core

import com.github.rosetta.core.parcel.WorkerRef
import com.github.rosetta.proto.hosted.ExecutorReady

/** An attached executor of a Sentry: its Worker identity, endpoint, and attach receipt. */
class ExecutorBinding(val worker: WorkerRef, val service: IExecutor, val ready: ExecutorReady) {
    val id get() = worker.id
}
