package com.github.asl.hilt.e2e.base

import javax.inject.Inject
import javax.inject.Singleton

@Singleton
class BaseSingletonRepo @Inject constructor() {
    val id: String = "base-singleton-${System.identityHashCode(this)}"
}
