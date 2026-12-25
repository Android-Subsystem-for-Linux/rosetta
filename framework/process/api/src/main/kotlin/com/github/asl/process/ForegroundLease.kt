package com.github.asl.process

/** Active dynamic foreground-service capability lease held on `SupervisorService`. */
interface ForegroundLease {
    /** Releases this lease idempotently. */
    suspend fun release()
}
