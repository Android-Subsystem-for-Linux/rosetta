package com.github.asl.process

import java.util.concurrent.atomic.AtomicReference

/** Process-wide one-shot holder for the single [EmployeeBirth] claimed in `:employeeN`. */
class EmployeeBirthStore {
    sealed interface ClaimResult {
        data class Claimed(val birth: EmployeeBirth) : ClaimResult

        data object Rejected : ClaimResult

        data object Duplicate : ClaimResult
    }

    private sealed interface State {
        data object Unclaimed : State

        data object Rejected : State

        data class Claimed(val birth: EmployeeBirth) : State
    }

    private val state = AtomicReference<State>(State.Unclaimed)

    /**
     * Atomically claims the process's sole [EmployeeBirth]. Any subsequent attempt returns
     * [ClaimResult.Duplicate]. If [resolve] returns `null` or throws, the store stays permanently
     * sealed as rejected so no later birth can slip into the same process.
     */
    fun claimOnce(resolve: () -> EmployeeBirth?): ClaimResult {
        if (!state.compareAndSet(State.Unclaimed, State.Rejected)) {
            return ClaimResult.Duplicate
        }
        val resolved = resolve() ?: return ClaimResult.Rejected
        state.set(State.Claimed(resolved))
        return ClaimResult.Claimed(resolved)
    }

    fun require(): EmployeeBirth = when (val current: State = state.get()) {
        is State.Claimed -> current.birth
        State.Unclaimed -> error("EmployeeBirth was not claimed in this process")
        State.Rejected -> error("EmployeeBirth was rejected in this process")
    }
}
