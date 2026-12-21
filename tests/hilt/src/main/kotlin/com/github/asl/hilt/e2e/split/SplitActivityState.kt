package com.github.asl.hilt.e2e.split

import dagger.hilt.android.scopes.ActivityScoped
import javax.inject.Inject

@ActivityScoped
class SplitActivityState @Inject constructor() {
    val id: String = "split-activity-${System.identityHashCode(this)}"
}
