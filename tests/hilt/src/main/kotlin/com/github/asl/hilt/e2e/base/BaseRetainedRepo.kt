package com.github.asl.hilt.e2e.base

import dagger.hilt.android.scopes.ActivityRetainedScoped
import javax.inject.Inject

@ActivityRetainedScoped
class BaseRetainedRepo @Inject constructor() {
    val id: String = "base-retained-${System.identityHashCode(this)}"
}
