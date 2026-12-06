package com.github.rosetta.startup

/** Outcome status of a task within a specific trigger execution. */
enum class TaskStatus {
    /** Executed during this trigger run and completed successfully. */
    SUCCEEDED,

    /** Already completed in a prior trigger run; result was reused immediately with zero cost. */
    CACHED,

    /** Failed with an exception (either directly or due to a failed upstream dependency). */
    FAILED,

    /** Exceeded its configured [Task.timeoutMs]. */
    TIMED_OUT,
}
