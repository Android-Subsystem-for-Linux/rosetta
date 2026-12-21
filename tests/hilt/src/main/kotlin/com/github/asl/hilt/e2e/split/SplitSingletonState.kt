package com.github.asl.hilt.e2e.split

import javax.inject.Inject
import javax.inject.Singleton

@Singleton
class SplitSingletonState @Inject constructor() {
    val id: String = "split-singleton-${System.identityHashCode(this)}"
}
