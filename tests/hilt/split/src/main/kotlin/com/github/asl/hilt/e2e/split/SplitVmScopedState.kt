package com.github.asl.hilt.e2e.split

import dagger.hilt.android.ViewModelLifecycle
import dagger.hilt.android.scopes.ViewModelScoped
import javax.inject.Inject

@ViewModelScoped
class SplitVmScopedState @Inject constructor(lifecycle: ViewModelLifecycle) {
    var clearedCount: Int = 0
        private set

    init {
        lifecycle.addOnClearedListener {
            clearedCount += 1
        }
    }
}
