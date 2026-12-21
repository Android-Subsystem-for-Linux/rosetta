package com.github.asl.hilt.e2e.split

import dagger.hilt.android.scopes.ActivityRetainedScoped
import javax.inject.Inject

@ActivityRetainedScoped
class SplitRetainedState @Inject constructor() {
    val id: String = "split-retained-${System.identityHashCode(this)}"
}
