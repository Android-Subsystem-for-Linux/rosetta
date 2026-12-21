package com.github.asl.hilt.e2e.split

import dagger.hilt.android.scopes.ViewScoped
import javax.inject.Inject

@ViewScoped
class SplitViewState @Inject constructor() {
    val id: String = "split-view-${System.identityHashCode(this)}"
}
