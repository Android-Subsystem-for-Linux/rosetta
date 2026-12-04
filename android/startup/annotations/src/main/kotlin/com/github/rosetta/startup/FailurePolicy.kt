package com.github.rosetta.startup

/** Defines how a startup batch reacts when a [Task] fails with an exception or timeout. */
enum class FailurePolicy {
    /** Propagate the failure and abort the enclosing trigger batch immediately (default). */
    FAIL_FAST,

    /**
     * Isolate the failure of this task: record it in [StartupStats] and notify listeners without
     * aborting unrelated sibling tasks in the same trigger batch.
     */
    ISOLATE,
}
