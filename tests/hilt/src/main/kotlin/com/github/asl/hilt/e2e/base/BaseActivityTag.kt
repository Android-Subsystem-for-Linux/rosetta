package com.github.asl.hilt.e2e.base

import dagger.hilt.android.scopes.ActivityScoped
import javax.inject.Inject

@ActivityScoped
class BaseActivityTag @Inject constructor() {
    val id: String = "base-activity-${System.identityHashCode(this)}"
}
