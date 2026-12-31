package com.github.asl.rosetta.dashboard

/**
 * Caps consecutive automatic runtime recoveries within [stableWindowMs] so a crash-looping
 * `:webui` process surfaces the failure UI instead of spinning in an unbounded reload loop.
 */
internal class BackendRecoveryBudget(
    private val maxAttempts: Int = MAX_ATTEMPTS,
    private val stableWindowMs: Long = STABLE_WINDOW_MS,
) {
    private var attempts = 0
    private var lastAttemptAtMs = UNSET_TIMESTAMP

    fun tryAcquire(nowMs: Long): Boolean {
        if (lastAttemptAtMs != UNSET_TIMESTAMP && nowMs - lastAttemptAtMs >= stableWindowMs) {
            attempts = 0
        }
        if (attempts >= maxAttempts) return false
        attempts++
        lastAttemptAtMs = nowMs
        return true
    }

    fun reset() {
        attempts = 0
        lastAttemptAtMs = UNSET_TIMESTAMP
    }

    private companion object {
        const val MAX_ATTEMPTS = 2
        const val STABLE_WINDOW_MS = 30_000L
        const val UNSET_TIMESTAMP = -1L
    }
}

/** Pure decision table for invalidating startup tasks and reconnecting `:webui` on reset. */
internal data class BackendResetPlan(
    val releaseEngine: Boolean,
    val reconnectWebUi: Boolean,
    val invalidateEngine: Boolean,
    val invalidateWebUiConnect: Boolean,
    val invalidateWebUiReady: Boolean,
) {
    companion object {
        fun compute(
            engineAlive: Boolean,
            webUiClientAlive: Boolean,
            cachedWebUiValid: Boolean,
            bindInProgress: Boolean,
            forceReconnect: Boolean,
        ): BackendResetPlan = BackendResetPlan(
            releaseEngine = !engineAlive,
            reconnectWebUi = !webUiClientAlive && (forceReconnect || !bindInProgress),
            invalidateEngine = !engineAlive,
            invalidateWebUiConnect = !cachedWebUiValid,
            invalidateWebUiReady = engineAlive && cachedWebUiValid,
        )
    }
}

/**
 * Pure recovery gating and route-preservation state machine shared by [DashboardBackendRecovery].
 * Tracks pending/active recovery, enforces [BackendRecoveryBudget], and defers reload while the UI
 * is backgrounded or paused behind a native Display.
 */
internal class BackendRecoveryState(
    private val budget: BackendRecoveryBudget = BackendRecoveryBudget(),
) {
    enum class Action {
        NONE,
        ALREADY_ACTIVE,
        FAIL_BOOTSTRAP,
        DEFERRED,
        START_RELOAD,
        BUDGET_EXHAUSTED,
    }

    private var pending = false
    private var active = false
    private var pendingPath: String? = null

    val hasPendingOrActive: Boolean
        get() = pending || active

    fun consumeRecoveryPath(): String? = pendingPath.also { pendingPath = null }

    fun resetBudget() = budget.reset()

    fun cancel() {
        pending = false
        active = false
        pendingPath = null
    }

    fun onSessionDisconnected(
        handedOver: Boolean,
        uiForeground: Boolean,
        recoveryPath: String?,
        nowMs: Long,
    ): Action {
        if (active) return Action.ALREADY_ACTIVE
        if (!handedOver) return Action.FAIL_BOOTSTRAP
        return requestRecovery(uiForeground, recoveryPath, nowMs)
    }

    fun scheduleRecovery(
        handedOver: Boolean,
        uiForeground: Boolean,
        recoveryPath: String?,
        nowMs: Long,
    ): Action {
        if (!handedOver) return Action.NONE
        if (active) return Action.ALREADY_ACTIVE
        return requestRecovery(uiForeground, recoveryPath, nowMs)
    }

    fun onForeground(
        handedOver: Boolean,
        uiForeground: Boolean,
        sessionDead: Boolean,
        recoveryPath: String?,
        nowMs: Long,
    ): Action {
        if (!handedOver) return Action.NONE
        if (active) return Action.ALREADY_ACTIVE
        if (!pending && !sessionDead) return Action.NONE
        return requestRecovery(uiForeground, recoveryPath, nowMs)
    }

    fun onRecoveryFailed() {
        pendingPath = null
    }

    fun onRecoveryFinished() {
        active = false
    }

    private fun requestRecovery(
        uiForeground: Boolean,
        recoveryPath: String?,
        nowMs: Long,
    ): Action {
        if (!uiForeground) {
            pending = true
            return Action.DEFERRED
        }
        if (!budget.tryAcquire(nowMs)) {
            pending = false
            pendingPath = null
            return Action.BUDGET_EXHAUSTED
        }
        pending = false
        pendingPath = recoveryPath
        active = true
        return Action.START_RELOAD
    }
}
