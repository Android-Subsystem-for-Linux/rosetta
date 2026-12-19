package com.github.asl.process

/** Active dynamic foreground-service capability lease held on [BossService]. */
interface ForegroundLease {
    /** Android [android.content.pm.ServiceInfo] `FOREGROUND_SERVICE_TYPE_*` bitmask leased. */
    val typeMask: Int

    /** Releases this lease idempotently. */
    suspend fun release()
}
