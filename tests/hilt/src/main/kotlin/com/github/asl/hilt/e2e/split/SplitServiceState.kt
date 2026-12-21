package com.github.asl.hilt.e2e.split

import dagger.hilt.android.scopes.ServiceScoped
import javax.inject.Inject

@ServiceScoped
class SplitServiceState @Inject constructor() {
    val id: String = "split-service-${System.identityHashCode(this)}"
}
