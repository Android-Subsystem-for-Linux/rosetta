package com.github.asl.hilt.e2e.base

import dagger.hilt.android.scopes.ServiceScoped
import javax.inject.Inject

@ServiceScoped
class BaseServiceTag @Inject constructor() {
    val id: String = "base-service-${System.identityHashCode(this)}"
}
